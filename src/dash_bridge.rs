use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::mpv::StreamHeaders;
use crate::security;

const MAX_MPD_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_REQ_LINE_BYTES: u64 = 8 * 1024;
const MAX_CONCURRENT_CLIENTS: usize = 32;
const MAX_SEGMENTS_PER_TRACK: usize = 4096;
const MAX_FORMAT_WIDTH: usize = 32;
const MAX_PROXY_SEGMENTS: usize = 2048;

/// Returns true if a stream URI points to an MPEG-DASH `.mpd` manifest.
pub fn is_dash_mpd_url(uri: &str) -> bool {
    let trimmed = uri.trim().to_ascii_lowercase();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return false;
    }
    let without_query = trimmed.split('?').next().unwrap_or(&trimmed);
    without_query.ends_with(".mpd")
        || trimmed.contains("format=mpd")
        || trimmed.contains(".mpd?")
        || trimmed.contains("/manifest.mpd")
}

struct BridgeCache {
    fetched_at: Option<Instant>,
    parsed: Option<ParsedMpd>,
    last_error: Option<String>,
    /// Monotonic media-sequence tracker per track key so live playlists increment cleanly.
    seq_maps: HashMap<String, SequenceTracker>,
    /// Allowlisted remote init/segment URLs parsed from the active MPD (used when proxying
    /// media segments through a local VPN bridge so zero traffic bypasses the VPN).
    next_seg_id: u64,
    url_to_seg_id: HashMap<String, u64>,
    seg_id_to_url: HashMap<u64, String>,
}

impl BridgeCache {
    fn register_segment_url(&mut self, remote_url: &str) -> u64 {
        if let Some(&id) = self.url_to_seg_id.get(remote_url) {
            return id;
        }
        let id = self.next_seg_id;
        self.next_seg_id = self.next_seg_id.saturating_add(1);
        self.url_to_seg_id.insert(remote_url.to_string(), id);
        self.seg_id_to_url.insert(id, remote_url.to_string());
        if self.seg_id_to_url.len() > MAX_PROXY_SEGMENTS {
            let cutoff = self.next_seg_id.saturating_sub((MAX_PROXY_SEGMENTS / 2) as u64);
            self.seg_id_to_url.retain(|&k, _| k >= cutoff);
            self.url_to_seg_id.retain(|_, &mut v| v >= cutoff);
        }
        id
    }

    fn lookup_segment_url(&self, id: u64) -> Option<String> {
        self.seg_id_to_url.get(&id).cloned()
    }
}

#[derive(Default)]
struct SequenceTracker {
    next_seq: u64,
    time_to_seq: HashMap<u64, u64>,
}

impl SequenceTracker {
    fn seq_for(&mut self, key: u64) -> u64 {
        if let Some(&s) = self.time_to_seq.get(&key) {
            return s;
        }
        let s = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        self.time_to_seq.insert(key, s);
        // Bound map size for long-running live streams.
        if self.time_to_seq.len() > 2048 {
            let cutoff = self.next_seq.saturating_sub(512);
            self.time_to_seq.retain(|_, v| *v >= cutoff);
        }
        s
    }
}

struct ActiveClientGuard(Arc<AtomicUsize>);
impl Drop for ActiveClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Lightweight local HTTP server that translates live & VOD MPEG-DASH (`.mpd`)
/// manifests into HLS v7 (`#EXT-X-MAP`) playlists on the fly so `libmpv` can
/// play fMP4 DASH streams natively with full hardware acceleration, even when
/// FFmpeg was built without `--enable-libxml2` / `dash`.
///
/// Endpoints are scoped under a per-session CSPRNG path token (`/<token>/...`), and
/// when a local VPN proxy is active, both manifests and media segments are proxied
/// through the bridge so zero DASH traffic can leak around the VPN.
pub struct DashToHlsBridge {
    master_url: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DashToHlsBridge {
    pub fn start(
        mpd_url: String,
        headers: StreamHeaders,
        proxy_url: Option<String>,
    ) -> Result<Self, String> {
        if !security::is_safe_http_url(&mpd_url) {
            return Err("DASH bridge only supports valid http:// or https:// MPD URLs".to_string());
        }
        if let Some(ref p) = proxy_url {
            if !p.trim().is_empty() {
                security::validate_proxy_url(p)?;
            }
        }

        let token = security::random_hex_token(16)?;
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed to bind local DASH bridge: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("Failed to read DASH bridge port: {e}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to configure DASH bridge socket: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let active_clients = Arc::new(AtomicUsize::new(0));
        let cache = Arc::new(Mutex::new(BridgeCache {
            fetched_at: None,
            parsed: None,
            last_error: None,
            seq_maps: HashMap::new(),
            next_seg_id: 1,
            url_to_seg_id: HashMap::new(),
            seg_id_to_url: HashMap::new(),
        }));

        let token_bg = token.clone();
        let handle = thread::Builder::new()
            .name("subeplay-dash-bridge".to_string())
            .spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let prev = active_clients.fetch_add(1, Ordering::AcqRel);
                            if prev >= MAX_CONCURRENT_CLIENTS {
                                active_clients.fetch_sub(1, Ordering::AcqRel);
                                let _ = stream.write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                                );
                                continue;
                            }
                            let guard = ActiveClientGuard(Arc::clone(&active_clients));
                            let url_c = mpd_url.clone();
                            let headers_c = headers.clone();
                            let proxy_c = proxy_url.clone();
                            let token_c = token_bg.clone();
                            let cache_c = Arc::clone(&cache);
                            let spawn_res = thread::Builder::new()
                                .name("subeplay-dash-req".to_string())
                                .spawn(move || {
                                    let _guard = guard;
                                    handle_http_client(
                                        stream,
                                        &token_c,
                                        &url_c,
                                        &headers_c,
                                        proxy_c.as_deref(),
                                        &cache_c,
                                    );
                                });
                            if spawn_res.is_err() {
                                // `guard` was moved into the closure only on Ok; on Err it drops automatically.
                            }
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn DASH bridge thread: {e}"))?;

        Ok(Self {
            master_url: format!("http://127.0.0.1:{}/{token}/master.m3u8", addr.port()),
            stop,
            handle: Some(handle),
        })
    }

    pub fn master_url(&self) -> &str {
        &self.master_url
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DashToHlsBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn strip_auth_prefix<'a>(path: &'a str, expected_token: &str) -> Option<&'a str> {
    let rest = path.strip_prefix('/')?;
    let (tok, sub) = rest.split_once('/')?;
    if security::constant_time_eq(tok.as_bytes(), expected_token.as_bytes()) {
        Some(sub)
    } else {
        None
    }
}

fn handle_http_client(
    mut stream: std::net::TcpStream,
    token: &str,
    mpd_url: &str,
    headers: &StreamHeaders,
    proxy_url: Option<&str>,
    cache: &Arc<Mutex<BridgeCache>>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    let req_line = {
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        if reader.by_ref().take(MAX_REQ_LINE_BYTES).read_line(&mut line).is_err() {
            return;
        }
        line
    };

    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
        let _ = stream.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }
    let is_head = method.eq_ignore_ascii_case("HEAD");

    let raw_path = parts
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("");

    let Some(subpath) = strip_auth_prefix(raw_path, token) else {
        let _ = stream.write_all(
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    };

    let proxy_segments = proxy_url.is_some_and(|p| !p.trim().is_empty());

    // Serve allowlisted proxied media segments when routing through a local VPN bridge.
    if let Some(id_str) = subpath.strip_prefix("seg/") {
        let seg_id = match id_str.parse::<u64>() {
            Ok(id) => id,
            Err(_) => {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                return;
            }
        };
        let remote_url = {
            let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            guard.lookup_segment_url(seg_id)
        };
        let Some(remote_url) = remote_url else {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        };
        serve_proxied_segment(&mut stream, &remote_url, headers, proxy_url, is_head);
        return;
    }

    let parsed = match get_or_refresh_mpd(mpd_url, headers, proxy_url, cache) {
        Ok(mpd) => mpd,
        Err(err) => {
            let status = if err.contains("403") {
                "403 Forbidden"
            } else if err.contains("404") {
                "404 Not Found"
            } else {
                "502 Bad Gateway"
            };
            let body = format!("# DASH bridge error: {err}\n");
            let resp_head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(resp_head.as_bytes());
            if !is_head {
                let _ = stream.write_all(body.as_bytes());
            }
            return;
        }
    };

    let body = if subpath == "master.m3u8" || subpath.is_empty() {
        render_master_playlist(&parsed)
    } else if subpath == "audio.m3u8" {
        if let Some(audio) = parsed.audio_tracks.first() {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            render_media_playlist_with_cache(
                audio,
                parsed.is_live,
                &format!("audio:{}", audio.rep_id),
                proxy_segments,
                &mut guard,
            )
        } else {
            String::new()
        }
    } else if let Some(rest) = subpath.strip_prefix("video_") {
        let idx = rest
            .strip_suffix(".m3u8")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        if let Some(video) = parsed
            .video_tracks
            .get(idx)
            .or_else(|| parsed.video_tracks.first())
        {
            let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
            render_media_playlist_with_cache(
                video,
                parsed.is_live,
                &format!("video:{}", video.rep_id),
                proxy_segments,
                &mut guard,
            )
        } else {
            String::new()
        }
    } else {
        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        return;
    };

    if body.is_empty() {
        let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(resp.as_bytes());
        return;
    }

    let resp_head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(resp_head.as_bytes());
    if !is_head {
        let _ = stream.write_all(body.as_bytes());
    }
}

fn build_ureq_agent(proxy_url: Option<&str>, read_timeout_secs: u64) -> Result<ureq::Agent, String> {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout_read(Duration::from_secs(read_timeout_secs));
    if let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        // Never silently fall back to a direct unproxied connection if proxy creation fails!
        let proxy = ureq::Proxy::new(p).map_err(|e| format!("Invalid VPN proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }
    Ok(builder.build())
}

fn apply_sanitized_headers(mut req: ureq::Request, headers: &StreamHeaders) -> ureq::Request {
    let ua = headers
        .user_agent
        .as_deref()
        .and_then(security::sanitize_http_header_value)
        .unwrap_or_else(|| crate::mpv::player::DEFAULT_BROWSER_USER_AGENT.to_string());
    req = req.set("User-Agent", &ua);
    if let Some(r) = headers
        .referrer
        .as_deref()
        .and_then(security::sanitize_http_url_header)
    {
        req = req.set("Referer", &r);
    }
    if let Some(o) = headers
        .origin
        .as_deref()
        .and_then(security::sanitize_http_url_header)
    {
        req = req.set("Origin", &o);
    }
    req
}

fn serve_proxied_segment(
    stream: &mut std::net::TcpStream,
    remote_url: &str,
    headers: &StreamHeaders,
    proxy_url: Option<&str>,
    is_head: bool,
) {
    let agent = match build_ureq_agent(proxy_url, 15) {
        Ok(a) => a,
        Err(_) => {
            let _ = stream.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
    };
    let req = apply_sanitized_headers(agent.get(remote_url), headers);
    let resp = match req.call() {
        Ok(r) => r,
        Err(_) => {
            let _ = stream.write_all(
                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
    };
    let ct = resp
        .header("Content-Type")
        .and_then(security::sanitize_http_header_value)
        .unwrap_or_else(|| "application/octet-stream".to_string());
    let mut reader = resp.into_reader();
    let mut buf = Vec::new();
    if reader
        .by_ref()
        .take(MAX_SEGMENT_BYTES)
        .read_to_end(&mut buf)
        .is_err()
    {
        let _ = stream.write_all(
            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        buf.len()
    );
    let _ = stream.write_all(head.as_bytes());
    if !is_head {
        let _ = stream.write_all(&buf);
    }
}

fn get_or_refresh_mpd(
    mpd_url: &str,
    headers: &StreamHeaders,
    proxy_url: Option<&str>,
    cache: &Arc<Mutex<BridgeCache>>,
) -> Result<ParsedMpd, String> {
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if guard
            .fetched_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(750))
        {
            if let Some(ref parsed) = guard.parsed {
                return Ok(parsed.clone());
            }
            if let Some(ref err) = guard.last_error {
                return Err(err.clone());
            }
        }
    }

    let fetched = fetch_and_parse_mpd(mpd_url, headers, proxy_url);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.fetched_at = Some(Instant::now());
    match fetched {
        Ok(parsed) => {
            guard.parsed = Some(parsed.clone());
            guard.last_error = None;
            Ok(parsed)
        }
        Err(err) => {
            guard.last_error = Some(err.clone());
            // If we have a recent cached manifest on a transient refresh blip, reuse it briefly.
            if let Some(ref prev) = guard.parsed {
                return Ok(prev.clone());
            }
            Err(err)
        }
    }
}

fn fetch_and_parse_mpd(
    mpd_url: &str,
    headers: &StreamHeaders,
    proxy_url: Option<&str>,
) -> Result<ParsedMpd, String> {
    let agent = build_ureq_agent(proxy_url, 10)?;
    let req = apply_sanitized_headers(agent.get(mpd_url), headers);

    let resp = req.call().map_err(|e| format!("MPD fetch failed: {e}"))?;
    let final_url = resp.get_url().to_string();
    if !security::is_safe_http_url(&final_url) {
        return Err("MPD redirect led to an unsupported URL scheme".to_string());
    }
    let mut reader = resp.into_reader();
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take(MAX_MPD_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| format!("Failed reading MPD body: {e}"))?;
    let xml = String::from_utf8_lossy(&buf);

    parse_mpd_xml(&xml, &final_url)
}

#[derive(Debug, Clone)]
pub struct DashSegment {
    pub seq_key: u64,
    pub duration_secs: f64,
    pub url: String,
}

#[derive(Debug, Clone)]
pub struct DashTrack {
    pub rep_id: String,
    pub bandwidth: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub codecs: Option<String>,
    pub lang: Option<String>,
    pub init_url: Option<String>,
    pub segments: Vec<DashSegment>,
    pub explicit_start_seq: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ParsedMpd {
    pub is_live: bool,
    pub video_tracks: Vec<DashTrack>,
    pub audio_tracks: Vec<DashTrack>,
}

#[derive(Debug, Clone, Default)]
struct SegmentTemplateSpec {
    timescale: u64,
    duration: Option<u64>,
    start_number: u64,
    initialization: Option<String>,
    media: Option<String>,
    timeline: Vec<(Option<u64>, u64, i64)>, // (t, d, r)
}

struct SegmentBuildCtx<'a> {
    base_url: &'a str,
    rep_id: &'a str,
    bandwidth: u64,
    is_live: bool,
    avail_start_secs: Option<f64>,
    period_start_secs: f64,
    time_shift_secs: f64,
}

pub fn parse_mpd_xml(xml: &str, mpd_url: &str) -> Result<ParsedMpd, String> {
    if !xml.contains("<MPD") && !xml.contains("<mpd") {
        return Err("Response is not a valid MPEG-DASH MPD manifest".to_string());
    }

    let mpd_open = extract_open_tag(xml, "MPD").unwrap_or_default();
    let mpd_type = get_xml_attr(&mpd_open, "type").unwrap_or_else(|| "static".to_string());
    let is_live = mpd_type.eq_ignore_ascii_case("dynamic");
    let avail_start = get_xml_attr(&mpd_open, "availabilityStartTime")
        .and_then(|s| parse_iso8601_utc_secs(&s));
    let time_shift_secs = get_xml_attr(&mpd_open, "timeShiftBufferDepth")
        .and_then(|s| parse_iso8601_duration(&s))
        .unwrap_or(30.0);

    let mpd_base = resolve_base_url(mpd_url, extract_first_element_text(xml, "BaseURL").as_deref());

    // Use the last <Period> for dynamic live manifests (active live period), or first for static.
    let periods = extract_elements(xml, "Period");
    let period_xml = if periods.is_empty() {
        xml.to_string()
    } else if is_live {
        periods.last().cloned().unwrap_or_default()
    } else {
        periods.first().cloned().unwrap_or_default()
    };

    let period_open = extract_open_tag(&period_xml, "Period").unwrap_or_default();
    let period_start_secs = get_xml_attr(&period_open, "start")
        .and_then(|s| parse_iso8601_duration(&s))
        .unwrap_or(0.0);
    let period_base = resolve_base_url(
        &mpd_base,
        extract_direct_base_url(&period_xml).as_deref(),
    );

    let mut video_tracks = Vec::new();
    let mut audio_tracks = Vec::new();
    let mut has_drm = false;

    for aset in extract_elements(&period_xml, "AdaptationSet") {
        if aset.contains("ContentProtection")
            && (aset.contains("cenc")
                || aset.contains("edef8ba9")
                || aset.contains("9a04f079"))
        {
            has_drm = true;
        }
        let aset_open = extract_open_tag(&aset, "AdaptationSet").unwrap_or_default();
        let aset_mime = get_xml_attr(&aset_open, "mimeType").unwrap_or_default();
        let aset_content = get_xml_attr(&aset_open, "contentType").unwrap_or_default();
        let aset_lang = get_xml_attr(&aset_open, "lang").and_then(|s| sanitize_hls_attr(&s));
        let aset_codecs = get_xml_attr(&aset_open, "codecs").and_then(|s| sanitize_hls_attr(&s));
        let aset_base = resolve_base_url(&period_base, extract_direct_base_url(&aset).as_deref());

        let aset_tmpl = extract_segment_template(&aset);

        for rep in extract_elements(&aset, "Representation") {
            let rep_open = extract_open_tag(&rep, "Representation").unwrap_or_default();
            let rep_id = get_xml_attr(&rep_open, "id").unwrap_or_else(|| "0".to_string());
            let bandwidth = get_xml_attr(&rep_open, "bandwidth")
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(1_000_000);
            let width = get_xml_attr(&rep_open, "width").and_then(|s| s.parse::<u32>().ok());
            let height = get_xml_attr(&rep_open, "height").and_then(|s| s.parse::<u32>().ok());
            let mime = get_xml_attr(&rep_open, "mimeType").unwrap_or_else(|| aset_mime.clone());
            let codecs = get_xml_attr(&rep_open, "codecs")
                .and_then(|s| sanitize_hls_attr(&s))
                .or_else(|| aset_codecs.clone());
            let rep_base =
                resolve_base_url(&aset_base, extract_direct_base_url(&rep).as_deref());

            let is_video = aset_content.eq_ignore_ascii_case("video")
                || mime.to_ascii_lowercase().starts_with("video/")
                || (width.is_some() && height.is_some());
            let is_audio = aset_content.eq_ignore_ascii_case("audio")
                || mime.to_ascii_lowercase().starts_with("audio/");
            if !is_video && !is_audio {
                continue;
            }

            let rep_tmpl = extract_segment_template(&rep);
            let Some(tmpl) = merge_templates(aset_tmpl.as_ref(), rep_tmpl.as_ref()) else {
                continue;
            };

            let init_url = tmpl.initialization.as_deref().and_then(|init| {
                let expanded = expand_dash_template(init, &rep_id, bandwidth, None, None);
                let resolved = resolve_segment_url(&rep_base, &expanded);
                security::is_safe_http_url(&resolved).then_some(resolved)
            });

            let build_ctx = SegmentBuildCtx {
                base_url: &rep_base,
                rep_id: &rep_id,
                bandwidth,
                is_live,
                avail_start_secs: avail_start,
                period_start_secs,
                time_shift_secs,
            };
            let (segments, explicit_start_seq) = build_segments(&tmpl, &build_ctx);
            if segments.is_empty() {
                continue;
            }

            let track = DashTrack {
                rep_id,
                bandwidth,
                width,
                height,
                codecs,
                lang: aset_lang.clone(),
                init_url,
                segments,
                explicit_start_seq,
            };
            if is_video {
                video_tracks.push(track);
            } else {
                audio_tracks.push(track);
            }
        }
    }

    // Sort highest quality first so libmpv picks the crispest stream automatically.
    video_tracks.sort_by_key(|t| std::cmp::Reverse(t.bandwidth));
    audio_tracks.sort_by_key(|t| std::cmp::Reverse(t.bandwidth));

    if video_tracks.is_empty() && audio_tracks.is_empty() {
        if has_drm {
            return Err("Channel stream is DRM-encrypted (Widevine/PlayReady)".to_string());
        }
        return Err("No playable MPEG-DASH video/audio tracks found in MPD".to_string());
    }

    Ok(ParsedMpd {
        is_live,
        video_tracks,
        audio_tracks,
    })
}

fn sanitize_hls_attr(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ','))
        .take(128)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn build_segments(
    tmpl: &SegmentTemplateSpec,
    ctx: &SegmentBuildCtx<'_>,
) -> (Vec<DashSegment>, Option<u64>) {
    let Some(media_pattern) = tmpl.media.as_deref() else {
        return (Vec::new(), None);
    };
    let timescale = tmpl.timescale.max(1) as f64;
    let mut segments = Vec::new();

    if !tmpl.timeline.is_empty() {
        let mut cur_time: u64 = 0;
        let mut seg_num: u64 = tmpl.start_number;
        for (t_opt, d, r) in &tmpl.timeline {
            if let Some(t) = t_opt {
                cur_time = *t;
            }
            // Cap repeat count to protect against malicious/corrupt manifests causing OOM/CPU DoS.
            let repeat_count: usize = if *r < 0 {
                1
            } else {
                ((*r as u64).saturating_add(1)).min(MAX_SEGMENTS_PER_TRACK as u64) as usize
            };
            for _ in 0..repeat_count {
                if segments.len() >= MAX_SEGMENTS_PER_TRACK {
                    break;
                }
                let expanded = expand_dash_template(
                    media_pattern,
                    ctx.rep_id,
                    ctx.bandwidth,
                    Some(seg_num),
                    Some(cur_time),
                );
                let resolved = resolve_segment_url(ctx.base_url, &expanded);
                if security::is_safe_http_url(&resolved) {
                    segments.push(DashSegment {
                        seq_key: cur_time,
                        duration_secs: (*d as f64 / timescale).max(0.2),
                        url: resolved,
                    });
                }
                cur_time = cur_time.saturating_add(*d);
                seg_num = seg_num.saturating_add(1);
            }
            if segments.len() >= MAX_SEGMENTS_PER_TRACK {
                break;
            }
        }
        // Keep the trailing live window (~10 segments) so libmpv joins near the live edge quickly.
        if ctx.is_live && segments.len() > 10 {
            let drain_n = segments.len() - 10;
            segments.drain(0..drain_n);
        }
        (segments, None)
    } else if let Some(dur) = tmpl.duration {
        let seg_dur = (dur as f64 / timescale).max(0.2);
        if ctx.is_live {
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs_f64())
                .unwrap_or(0.0);
            let elapsed =
                (now_secs - ctx.avail_start_secs.unwrap_or(0.0) - ctx.period_start_secs).max(0.0);
            let latest_offset = (elapsed / seg_dur).floor() as u64;
            let live_edge = tmpl
                .start_number
                .saturating_add(latest_offset)
                .saturating_sub(2);
            let window_count = ((ctx.time_shift_secs / seg_dur).floor() as u64).clamp(4, 10);
            let first = live_edge.saturating_sub(window_count);
            for n in first..=live_edge {
                let expanded =
                    expand_dash_template(media_pattern, ctx.rep_id, ctx.bandwidth, Some(n), None);
                let resolved = resolve_segment_url(ctx.base_url, &expanded);
                if security::is_safe_http_url(&resolved) {
                    segments.push(DashSegment {
                        seq_key: n,
                        duration_secs: seg_dur,
                        url: resolved,
                    });
                }
            }
            (segments, Some(first))
        } else {
            for i in 0..10 {
                let n = tmpl.start_number.saturating_add(i);
                let expanded =
                    expand_dash_template(media_pattern, ctx.rep_id, ctx.bandwidth, Some(n), None);
                let resolved = resolve_segment_url(ctx.base_url, &expanded);
                if security::is_safe_http_url(&resolved) {
                    segments.push(DashSegment {
                        seq_key: n,
                        duration_secs: seg_dur,
                        url: resolved,
                    });
                }
            }
            (segments, Some(tmpl.start_number))
        }
    } else {
        (Vec::new(), None)
    }
}

fn render_master_playlist(mpd: &ParsedMpd) -> String {
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    let has_audio = !mpd.audio_tracks.is_empty();
    if let Some(audio) = mpd.audio_tracks.first() {
        let lang = audio
            .lang
            .as_deref()
            .filter(|s| !s.is_empty() && *s != "und")
            .unwrap_or("und");
        out.push_str(&format!(
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"Audio\",LANGUAGE=\"{lang}\",DEFAULT=YES,AUTOSELECT=YES,URI=\"audio.m3u8\"\n"
        ));
    }

    if mpd.video_tracks.is_empty() && has_audio {
        let bw = mpd.audio_tracks[0].bandwidth;
        out.push_str(&format!("#EXT-X-STREAM-INF:BANDWIDTH={bw}\naudio.m3u8\n"));
        return out;
    }

    let audio_bw = mpd.audio_tracks.first().map(|a| a.bandwidth).unwrap_or(0);
    let audio_codec = mpd.audio_tracks.first().and_then(|a| a.codecs.as_deref());

    for (idx, v) in mpd.video_tracks.iter().enumerate() {
        let mut attrs = vec![format!("BANDWIDTH={}", v.bandwidth.saturating_add(audio_bw))];
        if let (Some(w), Some(h)) = (v.width, v.height) {
            attrs.push(format!("RESOLUTION={w}x{h}"));
        }
        match (v.codecs.as_deref(), audio_codec) {
            (Some(vc), Some(ac)) => attrs.push(format!("CODECS=\"{vc},{ac}\"")),
            (Some(vc), None) => attrs.push(format!("CODECS=\"{vc}\"")),
            _ => {}
        }
        if has_audio {
            attrs.push("AUDIO=\"audio\"".to_string());
        }
        out.push_str(&format!(
            "#EXT-X-STREAM-INF:{}\nvideo_{idx}.m3u8\n",
            attrs.join(",")
        ));
    }
    out
}

fn render_media_playlist_with_cache(
    track: &DashTrack,
    is_live: bool,
    track_key: &str,
    proxy_segments: bool,
    cache: &mut BridgeCache,
) -> String {
    let init_uri = track.init_url.as_ref().map(|u| {
        if proxy_segments {
            let id = cache.register_segment_url(u);
            format!("seg/{id}")
        } else {
            u.clone()
        }
    });

    let seg_uris: Vec<(u64, f64, String)> = track
        .segments
        .iter()
        .map(|s| {
            let uri = if proxy_segments {
                let id = cache.register_segment_url(&s.url);
                format!("seg/{id}")
            } else {
                s.url.clone()
            };
            (s.seq_key, s.duration_secs, uri)
        })
        .collect();

    let tracker = cache.seq_maps.entry(track_key.to_string()).or_default();
    render_media_playlist_entries(
        init_uri.as_deref(),
        &seg_uris,
        track.explicit_start_seq,
        is_live,
        tracker,
    )
}

#[cfg(test)]
fn render_media_playlist(
    track: &DashTrack,
    is_live: bool,
    tracker: &mut SequenceTracker,
) -> String {
    let seg_uris: Vec<(u64, f64, String)> = track
        .segments
        .iter()
        .map(|s| (s.seq_key, s.duration_secs, s.url.clone()))
        .collect();
    render_media_playlist_entries(
        track.init_url.as_deref(),
        &seg_uris,
        track.explicit_start_seq,
        is_live,
        tracker,
    )
}

fn render_media_playlist_entries(
    init_uri: Option<&str>,
    segments: &[(u64, f64, String)],
    explicit_start_seq: Option<u64>,
    is_live: bool,
    tracker: &mut SequenceTracker,
) -> String {
    let max_dur = segments
        .iter()
        .map(|(_, dur, _)| dur.ceil() as u64)
        .max()
        .unwrap_or(2)
        .max(1);

    let media_seq = match explicit_start_seq {
        Some(seq) => seq,
        None => segments
            .first()
            .map(|(seq_key, _, _)| tracker.seq_for(*seq_key))
            .unwrap_or(0),
    };
    // Register all segment keys in order so sequence numbers stay contiguous across refreshes.
    if explicit_start_seq.is_none() {
        for (seq_key, _, _) in segments {
            let _ = tracker.seq_for(*seq_key);
        }
    }

    let mut out = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{max_dur}\n#EXT-X-MEDIA-SEQUENCE:{media_seq}\n"
    );
    if !is_live {
        out.push_str("#EXT-X-PLAYLIST-TYPE:VOD\n");
    }
    if let Some(init) = init_uri {
        out.push_str(&format!("#EXT-X-MAP:URI=\"{init}\"\n"));
    }
    for (_, dur, uri) in segments {
        out.push_str(&format!("#EXTINF:{dur:.3},\n{uri}\n"));
    }
    if !is_live {
        out.push_str("#EXT-X-ENDLIST\n");
    }
    out
}

fn merge_templates(
    parent: Option<&SegmentTemplateSpec>,
    child: Option<&SegmentTemplateSpec>,
) -> Option<SegmentTemplateSpec> {
    match (parent, child) {
        (None, None) => None,
        (Some(p), None) => Some(p.clone()),
        (None, Some(c)) => Some(c.clone()),
        (Some(p), Some(c)) => Some(SegmentTemplateSpec {
            timescale: if c.timescale > 0 {
                c.timescale
            } else {
                p.timescale
            },
            duration: c.duration.or(p.duration),
            start_number: if c.start_number > 0 {
                c.start_number
            } else {
                p.start_number
            },
            initialization: c.initialization.clone().or_else(|| p.initialization.clone()),
            media: c.media.clone().or_else(|| p.media.clone()),
            timeline: if !c.timeline.is_empty() {
                c.timeline.clone()
            } else {
                p.timeline.clone()
            },
        }),
    }
}

fn extract_segment_template(xml: &str) -> Option<SegmentTemplateSpec> {
    let tmpl_el = extract_elements(xml, "SegmentTemplate").into_iter().next()?;
    let open = extract_open_tag(&tmpl_el, "SegmentTemplate").unwrap_or_default();
    let timescale = get_xml_attr(&open, "timescale")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1);
    let duration = get_xml_attr(&open, "duration").and_then(|s| s.parse::<u64>().ok());
    let start_number = get_xml_attr(&open, "startNumber")
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1);
    let initialization = get_xml_attr(&open, "initialization").map(|s| decode_xml_entities(&s));
    let media = get_xml_attr(&open, "media").map(|s| decode_xml_entities(&s));

    let mut timeline = Vec::new();
    if let Some(tl) = extract_elements(&tmpl_el, "SegmentTimeline")
        .into_iter()
        .next()
    {
        for s_tag in extract_self_or_open_tags(&tl, "S") {
            let t = get_xml_attr(&s_tag, "t").and_then(|v| v.parse::<u64>().ok());
            if let Some(d) = get_xml_attr(&s_tag, "d").and_then(|v| v.parse::<u64>().ok()) {
                let r = get_xml_attr(&s_tag, "r")
                    .and_then(|v| v.parse::<i64>().ok())
                    .unwrap_or(0);
                timeline.push((t, d, r));
            }
        }
    }

    Some(SegmentTemplateSpec {
        timescale,
        duration,
        start_number,
        initialization,
        media,
        timeline,
    })
}

fn expand_dash_template(
    pattern: &str,
    rep_id: &str,
    bandwidth: u64,
    number: Option<u64>,
    time: Option<u64>,
) -> String {
    let mut out = String::with_capacity(pattern.len() + 24);
    let mut rest = pattern;
    while let Some(dollar_idx) = rest.find('$') {
        out.push_str(&rest[..dollar_idx]);
        let after_first = &rest[dollar_idx + 1..];
        if let Some(end_idx) = after_first.find('$') {
            let token = &after_first[..end_idx];
            if token.is_empty() {
                out.push('$');
            } else if token == "RepresentationID" {
                out.push_str(rep_id);
            } else if token == "Bandwidth" {
                out.push_str(&bandwidth.to_string());
            } else if let Some(fmt_spec) = token.strip_prefix("Number") {
                if let Some(n) = number {
                    out.push_str(&format_dash_num(n, fmt_spec));
                }
            } else if let Some(fmt_spec) = token.strip_prefix("Time") {
                if let Some(t) = time {
                    out.push_str(&format_dash_num(t, fmt_spec));
                }
            } else {
                out.push('$');
                out.push_str(token);
                out.push('$');
            }
            rest = &after_first[end_idx + 1..];
        } else {
            out.push('$');
            rest = after_first;
        }
    }
    out.push_str(rest);
    out
}

fn format_dash_num(val: u64, fmt_spec: &str) -> String {
    // Handle optional printf width like `%05d` or `%06u`, strictly bounded to prevent OOM.
    if let Some(rest) = fmt_spec.strip_prefix('%') {
        let digits: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .take(4)
            .collect();
        if let Ok(width) = digits.parse::<usize>() {
            let safe_width = width.min(MAX_FORMAT_WIDTH);
            return format!("{val:0safe_width$}");
        }
    }
    val.to_string()
}

fn decode_xml_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn extract_open_tag(xml: &str, tag: &str) -> Option<String> {
    let needle = format!("<{tag}");
    let mut pos = 0;
    while let Some(idx) = xml[pos..].find(&needle) {
        let abs = pos + idx;
        let after = abs + needle.len();
        let next_ch = xml.as_bytes().get(after).copied().map(char::from);
        if matches!(next_ch, Some(' ' | '\t' | '\r' | '\n' | '>' | '/')) {
            let end = xml[after..].find('>')? + after + 1;
            return Some(xml[abs..end].to_string());
        }
        pos = after;
    }
    None
}

fn extract_self_or_open_tags(xml: &str, tag: &str) -> Vec<String> {
    let needle = format!("<{tag}");
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(idx) = xml[pos..].find(&needle) {
        let abs = pos + idx;
        let after = abs + needle.len();
        let next_ch = xml.as_bytes().get(after).copied().map(char::from);
        if matches!(next_ch, Some(' ' | '\t' | '\r' | '\n' | '>' | '/')) {
            if let Some(end_rel) = xml[after..].find('>') {
                let end = after + end_rel + 1;
                out.push(xml[abs..end].to_string());
                pos = end;
                continue;
            }
        }
        pos = after;
    }
    out
}

fn extract_elements(xml: &str, tag: &str) -> Vec<String> {
    let open_needle = format!("<{tag}");
    let close_needle = format!("</{tag}>");
    let mut out = Vec::new();
    let mut pos = 0;

    while let Some(idx) = xml[pos..].find(&open_needle) {
        let abs = pos + idx;
        let after = abs + open_needle.len();
        let next_ch = xml.as_bytes().get(after).copied().map(char::from);
        if !matches!(next_ch, Some(' ' | '\t' | '\r' | '\n' | '>' | '/')) {
            pos = after;
            continue;
        }
        let Some(gt_rel) = xml[after..].find('>') else {
            break;
        };
        let open_end = after + gt_rel + 1;
        // Self-closing tag `<Representation ... />`
        if xml[abs..open_end].trim_end().ends_with("/>") {
            out.push(xml[abs..open_end].to_string());
            pos = open_end;
            continue;
        }
        if let Some(close_rel) = xml[open_end..].find(&close_needle) {
            let elem_end = open_end + close_rel + close_needle.len();
            out.push(xml[abs..elem_end].to_string());
            pos = elem_end;
        } else {
            break;
        }
    }
    out
}

fn extract_first_element_text(xml: &str, tag: &str) -> Option<String> {
    let el = extract_elements(xml, tag).into_iter().next()?;
    let gt = el.find('>')?;
    let lt = el.rfind('<')?;
    if lt > gt {
        Some(decode_xml_entities(el[gt + 1..lt].trim()))
    } else {
        None
    }
}

fn extract_direct_base_url(xml: &str) -> Option<String> {
    // Only consider <BaseURL> if it appears before any nested child AdaptationSet/Representation.
    let limit = xml
        .find("<AdaptationSet")
        .or_else(|| xml.find("<Representation"))
        .unwrap_or(xml.len());
    extract_first_element_text(&xml[..limit], "BaseURL")
}

fn get_xml_attr(tag_text: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=");
    let mut pos = 0;
    while let Some(idx) = tag_text[pos..].find(&needle) {
        let abs = pos + idx;
        let prev_ok = abs == 0
            || matches!(
                tag_text.as_bytes()[abs - 1] as char,
                ' ' | '\t' | '\r' | '\n'
            );
        if !prev_ok {
            pos = abs + needle.len();
            continue;
        }
        let rest = &tag_text[abs + needle.len()..];
        let quote = rest.chars().next()?;
        if quote == '"' || quote == '\'' {
            let tail = &rest[1..];
            let end = tail.find(quote)?;
            return Some(tail[..end].to_string());
        }
        pos = abs + needle.len();
    }
    None
}

fn resolve_base_url(current_base: &str, child_base: Option<&str>) -> String {
    let Some(child) = child_base.map(str::trim).filter(|s| !s.is_empty()) else {
        return current_base.to_string();
    };
    resolve_segment_url(current_base, child)
}

fn resolve_segment_url(base_url: &str, rel: &str) -> String {
    let rel = rel.trim();
    if rel.starts_with("http://") || rel.starts_with("https://") {
        return rel.to_string();
    }
    if rel.starts_with("//") {
        if let Some(scheme_end) = base_url.find("://") {
            return format!("{}:{rel}", &base_url[..scheme_end]);
        }
    }
    if rel.starts_with('/') {
        if let Some(scheme_end) = base_url.find("://") {
            let after = &base_url[scheme_end + 3..];
            let host_end = after.find('/').unwrap_or(after.len());
            return format!("{}{rel}", &base_url[..scheme_end + 3 + host_end]);
        }
    }
    let clean = base_url.split('?').next().unwrap_or(base_url);
    if clean.ends_with('/') {
        format!("{clean}{rel}")
    } else if let Some(slash) = clean.rfind('/') {
        format!("{}/{rel}", &clean[..slash])
    } else {
        rel.to_string()
    }
}

fn parse_iso8601_duration(s: &str) -> Option<f64> {
    let rest = s.trim().strip_prefix('P')?;
    let mut total = 0.0;
    let mut in_time = false;
    let mut num = String::new();
    for ch in rest.chars() {
        if ch == 'T' {
            in_time = true;
            continue;
        }
        if ch.is_ascii_digit() || ch == '.' {
            num.push(ch);
            continue;
        }
        let val: f64 = num.parse().ok()?;
        if !val.is_finite() || val < 0.0 {
            return None;
        }
        num.clear();
        match (in_time, ch) {
            (false, 'D') => total += val * 86_400.0,
            (true, 'H') => total += val * 3_600.0,
            (true, 'M') => total += val * 60.0,
            (true, 'S') => total += val,
            _ => {}
        }
    }
    if total.is_finite() {
        Some(total)
    } else {
        None
    }
}

fn parse_iso8601_utc_secs(s: &str) -> Option<f64> {
    // Minimal parser for `YYYY-MM-DDTHH:MM:SS(.fff)Z` with strict range validation.
    let clean = s.trim().trim_end_matches('Z');
    let (date_part, time_part) = clean.split_once('T')?;
    let mut d_it = date_part.split('-');
    let year: i64 = d_it.next()?.parse().ok()?;
    let month: u32 = d_it.next()?.parse().ok()?;
    let day: u32 = d_it.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(1970..=9999).contains(&year) {
        return None;
    }
    let mut t_it = time_part.split(':');
    let hour: u64 = t_it.next()?.parse().ok()?;
    let min: u64 = t_it.next()?.parse().ok()?;
    let sec: f64 = t_it.next()?.parse().ok()?;
    if hour > 23 || min > 59 || !sec.is_finite() || !(0.0..=60.0).contains(&sec) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days as f64 * 86_400.0 + hour as f64 * 3_600.0 + min as f64 * 60.0 + sec)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_dash_mpd_urls() {
        assert!(is_dash_mpd_url(
            "https://cdn4.skygo.mn/live/disk1/MNB_World/DASH-FTA/MNB_World.mpd"
        ));
        assert!(is_dash_mpd_url(
            "https://example.com/stream/manifest.mpd?token=abc"
        ));
        assert!(!is_dash_mpd_url("https://example.com/live/index.m3u8"));
    }

    #[test]
    fn parses_live_mnb_world_mpd_into_hls_v7() {
        let sample = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD type="dynamic" availabilityStartTime="2015-01-01T00:00:03Z">
  <Period id="p1" start="PT95657H7M29S">
    <AdaptationSet id="1" mimeType="audio/mp4" lang="und" contentType="audio">
      <SegmentTemplate timescale="10000000" initialization="MNB_World-$RepresentationID$-init.mp4" media="MNB_World-$RepresentationID$-$Time$.mp4">
        <SegmentTimeline>
          <S t="10000000" d="10000000" r="2" />
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="mp4a_380800=1" bandwidth="380800" codecs="mp4a.40.2" />
    </AdaptationSet>
    <AdaptationSet id="2" mimeType="video/mp4" contentType="video">
      <SegmentTemplate timescale="10000000" initialization="MNB_World-$RepresentationID$-init.mp4" media="MNB_World-$RepresentationID$-$Time$.mp4">
        <SegmentTimeline>
          <S t="10000000" d="10000000" r="2" />
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="avc1_2000000=34" bandwidth="2000000" width="854" height="480" codecs="avc1.4d401e" />
      <Representation id="avc1_6000000=36" bandwidth="6000000" width="1920" height="1080" codecs="avc1.4d4028" />
    </AdaptationSet>
  </Period>
</MPD>"#;

        let parsed = parse_mpd_xml(
            sample,
            "https://cdn4.skygo.mn/live/disk1/MNB_World/DASH-FTA/MNB_World.mpd",
        )
        .expect("should parse MPD");
        assert!(parsed.is_live);
        assert_eq!(parsed.video_tracks.len(), 2);
        assert_eq!(parsed.video_tracks[0].height, Some(1080));
        assert_eq!(parsed.audio_tracks.len(), 1);
        assert_eq!(parsed.video_tracks[0].segments.len(), 3);
        assert_eq!(
            parsed.video_tracks[0].init_url.as_deref(),
            Some("https://cdn4.skygo.mn/live/disk1/MNB_World/DASH-FTA/MNB_World-avc1_6000000=36-init.mp4")
        );
        assert_eq!(
            parsed.video_tracks[0].segments[1].url,
            "https://cdn4.skygo.mn/live/disk1/MNB_World/DASH-FTA/MNB_World-avc1_6000000=36-20000000.mp4"
        );

        let master = render_master_playlist(&parsed);
        assert!(master.contains("#EXT-X-MEDIA:TYPE=AUDIO"));
        assert!(master.contains("RESOLUTION=1920x1080"));
        assert!(master.contains("video_0.m3u8"));

        let mut tracker = SequenceTracker::default();
        let media = render_media_playlist(&parsed.video_tracks[0], true, &mut tracker);
        assert!(media.contains("#EXT-X-MAP:URI=\"https://cdn4.skygo.mn/"));
        assert!(media.contains("#EXTINF:1.000,"));
        assert!(!media.contains("#EXT-X-ENDLIST"));
    }

    #[test]
    fn resists_dos_repeat_counts_huge_width_and_hls_injection() {
        let malicious = r#"<?xml version="1.0" encoding="utf-8"?>
<MPD type="static" availabilityStartTime="2020-00-00T99:99:99Z">
  <Period>
    <AdaptationSet mimeType="video/mp4" contentType="video" lang="en&#10;#EXT-X-KEY:METHOD=AES-128">
      <SegmentTemplate timescale="1000" initialization="init.mp4&quot;&#10;#EXT-X-KEY" media="seg-$Number%999999999d$.m4s">
        <SegmentTimeline>
          <S t="0" d="1000" r="999999999999" />
        </SegmentTimeline>
      </SegmentTemplate>
      <Representation id="v1" bandwidth="1000000" codecs="avc1.4d401e&quot;,URI=&quot;file:///etc/passwd" />
    </AdaptationSet>
  </Period>
</MPD>"#;

        let parsed = parse_mpd_xml(malicious, "https://example.com/live/test.mpd")
            .expect("should safely parse bounded MPD");
        assert_eq!(parsed.video_tracks[0].segments.len(), MAX_SEGMENTS_PER_TRACK);
        // Malicious init URL containing quote/newline was dropped
        assert!(parsed.video_tracks[0].init_url.is_none());
        // Format width was clamped (no OOM)
        assert!(parsed.video_tracks[0].segments[0].url.len() < 120);
        // Master playlist contains no injected quotes or newlines
        let master = render_master_playlist(&parsed);
        assert!(!master.contains("file:///etc/passwd"));
        assert!(!master.contains("EXT-X-KEY"));
    }

    #[test]
    fn preserves_utf8_in_dash_template_and_validates_auth_prefix() {
        let expanded = expand_dash_template("動画-$RepresentationID$-$Number%03d$.m4s", "hd", 0, Some(7), None);
        assert_eq!(expanded, "動画-hd-007.m4s");

        assert_eq!(strip_auth_prefix("/abc123/master.m3u8", "abc123"), Some("master.m3u8"));
        assert_eq!(strip_auth_prefix("/wrong/master.m3u8", "abc123"), None);
        assert_eq!(strip_auth_prefix("/master.m3u8", "abc123"), None);
        assert!(parse_iso8601_utc_secs("2020-00-00T00:00:00Z").is_none());
    }
}
