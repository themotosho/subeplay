use std::collections::HashSet;
use std::io::Read;
use std::time::Duration;

use serde_json::{json, Value};

use crate::security;

const INNERTUBE_PLAYER_URL: &str = "https://www.youtube.com/youtubei/v1/player?prettyPrint=false";
const INNERTUBE_SEARCH_URL: &str = "https://www.youtube.com/youtubei/v1/search?prettyPrint=false";
pub const YOUTUBE_ANDROID_USER_AGENT: &str =
    "com.google.android.youtube/20.10.38 (Linux; U; Android 11) gzip";
const YOUTUBE_IOS_USER_AGENT: &str =
    "com.google.ios.youtube/20.10.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)";
const YOUTUBE_WEB_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const MAX_PLAYER_JSON_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SEARCH_JSON_BYTES: u64 = 6 * 1024 * 1024;
const MAX_HLS_MANIFEST_BYTES: u64 = 512 * 1024;
const MAX_SEARCH_WALK_DEPTH: usize = 32;
const LIVE_ONLY_SEARCH_PARAMS: &str = "EgJAAQ%3D%3D";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedYouTubeStream {
    pub playback_url: String,
    pub user_agent: String,
    pub title: Option<String>,
    pub quality_label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YouTubeSearchResult {
    pub video_id: String,
    pub url: String,
    pub title: String,
    pub channel: String,
    pub duration_label: String,
    pub is_live: bool,
    pub meta: String,
}

/// Strictly validates a standard 11-character YouTube video ID.
pub fn is_valid_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Canonical watch URL for a validated YouTube video ID.
pub fn canonical_watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

/// Extracts and validates an 11-character YouTube video ID from standard YouTube URLs:
/// `youtube.com/watch?v=...`, `youtube-nocookie.com/embed/...`, `youtube.com/live/...`,
/// `youtube.com/shorts/...`, and `youtu.be/...`.
pub fn extract_youtube_video_id(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if !security::is_safe_http_url(trimmed) {
        return None;
    }

    let after_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)?;
    let (authority, path_and_query) = match after_scheme.find(['/', '?', '#']) {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };

    // Reject userinfo (`user@host`) spoofing.
    if authority.contains('@') {
        return None;
    }
    let host = authority
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();

    let is_short_host = matches!(host.as_str(), "youtu.be" | "www.youtu.be");
    let is_youtube_host = matches!(
        host.as_str(),
        "youtube.com"
            | "www.youtube.com"
            | "m.youtube.com"
            | "music.youtube.com"
            | "youtube-nocookie.com"
            | "www.youtube-nocookie.com"
    );

    if !is_short_host && !is_youtube_host {
        return None;
    }

    let without_frag = path_and_query.split('#').next().unwrap_or("");
    let (path, query) = match without_frag.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (without_frag, None),
    };

    let candidate = if is_short_host {
        path.trim_start_matches('/').split('/').next()
    } else {
        let mut segs = path.trim_start_matches('/').split('/');
        match segs.next() {
            Some("embed" | "live" | "shorts" | "v") => segs.next(),
            Some("watch") => query.and_then(|q| {
                q.split('&')
                    .filter_map(|pair| pair.split_once('='))
                    .find(|(k, _)| *k == "v")
                    .map(|(_, v)| v)
            }),
            _ => None,
        }
    };

    candidate
        .filter(|id| is_valid_video_id(id))
        .map(str::to_string)
}

pub fn is_youtube_url(uri: &str) -> bool {
    extract_youtube_video_id(uri).is_some()
}

/// Resolves a YouTube Live (or VOD) URL directly into a playable HLS variant or stream URL
/// via YouTube's InnerTube player endpoint — no external `yt-dlp` binary required.
/// All requests honor `proxy_url` (fail-closed if invalid) to preserve VPN / Kill Switch guarantees.
pub fn resolve_youtube_stream(
    uri: &str,
    proxy_url: Option<&str>,
) -> Result<ResolvedYouTubeStream, String> {
    let video_id = extract_youtube_video_id(uri)
        .ok_or_else(|| "Not a valid YouTube video or live stream URL".to_string())?;

    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(12));
    if let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = ureq::Proxy::new(p).map_err(|e| format!("Invalid VPN proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }
    let agent = builder.build();

    let android_body = json!({
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
        "context": {
            "client": {
                "clientName": "ANDROID",
                "clientVersion": "20.10.38",
                "androidSdkVersion": 30,
                "hl": "en",
                "gl": "US"
            }
        }
    });

    match query_innertube(&agent, &android_body, YOUTUBE_ANDROID_USER_AGENT) {
        Ok(resolved) => Ok(resolved),
        Err(android_err) => {
            // Secondary fallback with IOS client in case a stream is restricted on Android.
            let ios_body = json!({
                "videoId": video_id,
                "contentCheckOk": true,
                "racyCheckOk": true,
                "context": {
                    "client": {
                        "clientName": "IOS",
                        "clientVersion": "20.10.4",
                        "deviceMake": "Apple",
                        "deviceModel": "iPhone16,2",
                        "osName": "iPhone",
                        "osVersion": "18.3.2.22D82",
                        "hl": "en",
                        "gl": "US"
                    }
                }
            });
            query_innertube(&agent, &ios_body, YOUTUBE_IOS_USER_AGENT)
                .map_err(|_| android_err)
        }
    }
}

fn query_innertube(
    agent: &ureq::Agent,
    payload: &Value,
    user_agent: &str,
) -> Result<ResolvedYouTubeStream, String> {
    let body_str =
        serde_json::to_string(payload).map_err(|e| format!("YouTube request error: {e}"))?;

    let resp = agent
        .post(INNERTUBE_PLAYER_URL)
        .set("Content-Type", "application/json")
        .set("User-Agent", user_agent)
        .send_string(&body_str)
        .map_err(|e| format!("YouTube lookup failed: {e}"))?;

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(MAX_PLAYER_JSON_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Failed reading YouTube response: {e}"))?;

    let doc: Value =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid YouTube response: {e}"))?;

    let status = doc
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN");
    if status != "OK" {
        let reason = doc
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .unwrap_or("Stream unavailable or offline");
        return Err(format!("YouTube ({status}): {reason}"));
    }

    let title = doc
        .pointer("/videoDetails/title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    // 1. Live streams (and some VODs) expose an HLS manifest URL.
    // YouTube's live master `hls_variant` lists 6 sliding-window 1s playlists; probing all 6 at
    // once causes FFmpeg's HLS demuxer to stall on expired segments. Picking the highest-bandwidth
    // single variant playlist starts playback cleanly in ~1-3 seconds.
    if let Some(hls_master) = doc
        .pointer("/streamingData/hlsManifestUrl")
        .and_then(Value::as_str)
        .filter(|u| security::is_safe_http_url(u))
    {
        if let Ok((variant_url, quality_label)) =
            fetch_best_hls_variant(agent, hls_master, user_agent)
        {
            return Ok(ResolvedYouTubeStream {
                playback_url: variant_url,
                user_agent: user_agent.to_string(),
                title,
                quality_label,
            });
        }
        return Ok(ResolvedYouTubeStream {
            playback_url: hls_master.to_string(),
            user_agent: user_agent.to_string(),
            title,
            quality_label: None,
        });
    }

    // 2. Fallback for non-live progressive YouTube videos (`streamingData.formats`).
    if let Some(formats) = doc
        .pointer("/streamingData/formats")
        .and_then(Value::as_array)
    {
        let best = formats
            .iter()
            .filter_map(|fmt| {
                let url = fmt.get("url").and_then(Value::as_str)?;
                if !security::is_safe_http_url(url) {
                    return None;
                }
                let height = fmt.get("height").and_then(Value::as_u64).unwrap_or(0);
                let bitrate = fmt.get("bitrate").and_then(Value::as_u64).unwrap_or(0);
                let quality = fmt
                    .get("qualityLabel")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| (height > 0).then(|| format!("{height}p")));
                Some(((height, bitrate), url.to_string(), quality))
            })
            .max_by_key(|(rank, _, _)| *rank);

        if let Some((_, url, quality_label)) = best {
            return Ok(ResolvedYouTubeStream {
                playback_url: url,
                user_agent: user_agent.to_string(),
                title,
                quality_label,
            });
        }
    }

    Err("No playable live HLS or progressive stream found for this YouTube URL".to_string())
}

fn fetch_best_hls_variant(
    agent: &ureq::Agent,
    master_url: &str,
    user_agent: &str,
) -> Result<(String, Option<String>), String> {
    let resp = agent
        .get(master_url)
        .set("User-Agent", user_agent)
        .call()
        .map_err(|e| format!("HLS master fetch failed: {e}"))?;

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(MAX_HLS_MANIFEST_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("HLS master read failed: {e}"))?;

    let text = String::from_utf8_lossy(&bytes);
    Ok(select_best_hls_variant(&text, master_url))
}

/// Parses an HLS master playlist and returns the highest-bandwidth safe variant URL
/// along with an optional quality label (e.g. `"1080p"`).
pub fn select_best_hls_variant(master_m3u8: &str, master_url: &str) -> (String, Option<String>) {
    let mut best: Option<(u64, String, Option<String>)> = None;
    let mut pending_info: Option<(u64, Option<String>)> = None;

    for raw_line in master_m3u8.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let bw = parse_hls_u64_attr(attrs, "BANDWIDTH").unwrap_or(0);
            let quality = parse_hls_resolution_label(attrs);
            pending_info = Some((bw, quality));
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Some((bw, quality)) = pending_info.take() {
            let resolved = resolve_hls_url(line, master_url);
            if security::is_safe_http_url(&resolved)
                && best.as_ref().is_none_or(|(best_bw, _, _)| bw >= *best_bw)
            {
                best = Some((bw, resolved, quality));
            }
        }
    }

    match best {
        Some((_, url, quality)) => (url, quality),
        None => (master_url.to_string(), None),
    }
}

fn parse_hls_u64_attr(attrs: &str, key: &str) -> Option<u64> {
    let prefix = format!("{key}=");
    for part in attrs.split(',') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix(&prefix) {
            if let Ok(num) = val.trim().parse::<u64>() {
                return Some(num);
            }
        }
    }
    None
}

fn parse_hls_resolution_label(attrs: &str) -> Option<String> {
    for part in attrs.split(',') {
        let trimmed = part.trim();
        if let Some(val) = trimmed.strip_prefix("RESOLUTION=") {
            if let Some((_, h)) = val.trim().split_once('x') {
                if let Ok(height) = h.parse::<u32>() {
                    if height > 0 {
                        return Some(format!("{height}p"));
                    }
                }
            }
        }
    }
    None
}

fn resolve_hls_url(raw: &str, base_url: &str) -> String {
    if raw.contains("://") {
        return raw.to_string();
    }
    if raw.starts_with("//") {
        if let Some(scheme_end) = base_url.find("://") {
            return format!("{}:{raw}", &base_url[..scheme_end]);
        }
    }
    if raw.starts_with('/') {
        if let Some(scheme_end) = base_url.find("://") {
            let after_scheme = &base_url[scheme_end + 3..];
            let host_end = after_scheme.find('/').unwrap_or(after_scheme.len());
            return format!("{}{raw}", &base_url[..scheme_end + 3 + host_end]);
        }
    }
    let clean_base = base_url.split('?').next().unwrap_or(base_url);
    if let Some(slash) = clean_base.rfind('/') {
        format!("{}/{raw}", &clean_base[..slash])
    } else {
        raw.to_string()
    }
}

/// Searches public YouTube streams and videos via YouTube's InnerTube search endpoint
/// (no API key or external `yt-dlp` binary required). Honors `proxy_url` (fail-closed if invalid).
pub fn search_youtube(
    query: &str,
    live_only: bool,
    proxy_url: Option<&str>,
    max_results: usize,
) -> Result<Vec<YouTubeSearchResult>, String> {
    let cleaned_query: String = query
        .trim()
        .chars()
        .filter(|c| !c.is_control() && *c != '\0')
        .take(200)
        .collect();
    let cleaned_query = cleaned_query.trim();
    if cleaned_query.is_empty() {
        return Ok(Vec::new());
    }

    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(12));
    if let Some(p) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = ureq::Proxy::new(p).map_err(|e| format!("Invalid VPN proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }
    let agent = builder.build();

    let mut payload = json!({
        "query": cleaned_query,
        "context": {
            "client": {
                "clientName": "WEB",
                "clientVersion": "2.20250319.01.00",
                "hl": "en",
                "gl": "US"
            }
        }
    });
    if live_only {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("params".to_string(), json!(LIVE_ONLY_SEARCH_PARAMS));
        }
    }

    let body_str =
        serde_json::to_string(&payload).map_err(|e| format!("YouTube search error: {e}"))?;
    let resp = agent
        .post(INNERTUBE_SEARCH_URL)
        .set("Content-Type", "application/json")
        .set("User-Agent", YOUTUBE_WEB_USER_AGENT)
        .send_string(&body_str)
        .map_err(|e| format!("YouTube search failed: {e}"))?;

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(MAX_SEARCH_JSON_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Failed reading YouTube search response: {e}"))?;

    let doc: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Invalid YouTube search response: {e}"))?;

    Ok(parse_youtube_search_response(&doc, live_only, max_results))
}

/// Parses an InnerTube `/youtubei/v1/search` JSON response into validated `YouTubeSearchResult`s.
pub fn parse_youtube_search_response(
    doc: &Value,
    live_only: bool,
    max_results: usize,
) -> Vec<YouTubeSearchResult> {
    let mut results = Vec::new();
    let mut seen_ids = HashSet::new();
    if max_results == 0 {
        return results;
    }
    collect_video_renderers(doc, live_only, max_results, 0, &mut seen_ids, &mut results);
    results
}

fn collect_video_renderers(
    val: &Value,
    live_only: bool,
    max_results: usize,
    depth: usize,
    seen_ids: &mut HashSet<String>,
    out: &mut Vec<YouTubeSearchResult>,
) {
    if depth > MAX_SEARCH_WALK_DEPTH || out.len() >= max_results {
        return;
    }
    match val {
        Value::Object(map) => {
            if let Some(vr) = map.get("videoRenderer") {
                if let Some(item) = parse_video_renderer(vr) {
                    if (!live_only || item.is_live) && seen_ids.insert(item.video_id.clone()) {
                        out.push(item);
                    }
                }
                return;
            }
            for child in map.values() {
                collect_video_renderers(child, live_only, max_results, depth + 1, seen_ids, out);
                if out.len() >= max_results {
                    return;
                }
            }
        }
        Value::Array(arr) => {
            for child in arr {
                collect_video_renderers(child, live_only, max_results, depth + 1, seen_ids, out);
                if out.len() >= max_results {
                    return;
                }
            }
        }
        _ => {}
    }
}

fn parse_video_renderer(vr: &Value) -> Option<YouTubeSearchResult> {
    let video_id = vr.get("videoId").and_then(Value::as_str)?;
    if !is_valid_video_id(video_id) {
        return None;
    }

    let title = sanitize_text(&extract_yt_text(vr.get("title")?));
    if title.is_empty() {
        return None;
    }

    let channel = vr
        .get("ownerText")
        .or_else(|| vr.get("longBylineText"))
        .or_else(|| vr.get("shortBylineText"))
        .map(|v| sanitize_text(&extract_yt_text(v)))
        .unwrap_or_default();

    let length_text = vr
        .get("lengthText")
        .map(|v| sanitize_text(&extract_yt_text(v)))
        .unwrap_or_default();

    let has_live_badge = vr
        .get("badges")
        .and_then(Value::as_array)
        .is_some_and(|badges| {
            badges.iter().any(|b| {
                b.pointer("/metadataBadgeRenderer/label")
                    .and_then(Value::as_str)
                    .is_some_and(|lbl| lbl.to_ascii_uppercase().contains("LIVE"))
            })
        });

    let has_live_overlay = vr
        .get("thumbnailOverlays")
        .and_then(Value::as_array)
        .is_some_and(|overlays| {
            overlays.iter().any(|ov| {
                ov.pointer("/thumbnailOverlayTimeStatusRenderer/style")
                    .and_then(Value::as_str)
                    .is_some_and(|st| st.eq_ignore_ascii_case("LIVE"))
            })
        });

    let is_live = has_live_badge || has_live_overlay || length_text.is_empty();
    let duration_label = if is_live {
        "LIVE".to_string()
    } else {
        length_text
    };

    let meta = vr
        .get("viewCountText")
        .or_else(|| vr.get("shortViewCountText"))
        .map(|v| sanitize_text(&extract_yt_text(v)))
        .unwrap_or_default();

    Some(YouTubeSearchResult {
        video_id: video_id.to_string(),
        url: canonical_watch_url(video_id),
        title,
        channel,
        duration_label,
        is_live,
        meta,
    })
}

fn extract_yt_text(val: &Value) -> String {
    if let Some(simple) = val.get("simpleText").and_then(Value::as_str) {
        return simple.to_string();
    }
    if let Some(runs) = val.get("runs").and_then(Value::as_array) {
        let mut buf = String::new();
        for run in runs {
            if let Some(t) = run.get("text").and_then(Value::as_str) {
                buf.push_str(t);
            }
        }
        return buf;
    }
    String::new()
}

fn sanitize_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && *c != '\0')
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_validates_youtube_video_ids() {
        assert_eq!(
            extract_youtube_video_id("https://www.youtube-nocookie.com/embed/Anr15FA9OCI"),
            Some("Anr15FA9OCI".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("https://www.youtube.com/watch?v=-RogqxfnBdg&feature=share"),
            Some("-RogqxfnBdg".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("https://youtu.be/coYw-eVU0Ks?t=10"),
            Some("coYw-eVU0Ks".to_string())
        );
        assert_eq!(
            extract_youtube_video_id("https://www.youtube.com/live/3Z7ZOgCT4SU"),
            Some("3Z7ZOgCT4SU".to_string())
        );
        // Reject spoofed hosts, invalid lengths, and non-HTTP schemes
        assert_eq!(
            extract_youtube_video_id("https://youtube.com@evil.example/watch?v=Anr15FA9OCI"),
            None
        );
        assert_eq!(
            extract_youtube_video_id("https://evil-youtube.com/watch?v=Anr15FA9OCI"),
            None
        );
        assert_eq!(
            extract_youtube_video_id("https://www.youtube.com/watch?v=short"),
            None
        );
        assert_eq!(
            extract_youtube_video_id("file:///youtube.com/embed/Anr15FA9OCI"),
            None
        );
    }

    #[test]
    fn selects_highest_bandwidth_safe_hls_variant() {
        let master = "\
#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=507418,RESOLUTION=426x240,FRAME-RATE=30
https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/92/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=4920000,RESOLUTION=1920x1080,FRAME-RATE=30
https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/96/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=9999999,RESOLUTION=3840x2160
file:///etc/passwd
#EXT-X-STREAM-INF:BANDWIDTH=2447970,RESOLUTION=1280x720,FRAME-RATE=30
https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/95/index.m3u8
";
        let (url, quality) = select_best_hls_variant(
            master,
            "https://manifest.googlevideo.com/api/manifest/hls_variant/index.m3u8",
        );
        assert_eq!(
            url,
            "https://manifest.googlevideo.com/api/manifest/hls_playlist/itag/96/index.m3u8"
        );
        assert_eq!(quality.as_deref(), Some("1080p"));
    }

    #[test]
    fn parses_youtube_search_results_and_filters_invalid_ids() {
        let doc = json!({
            "contents": {
                "twoColumnSearchResultsRenderer": {
                    "primaryContents": {
                        "sectionListRenderer": {
                            "contents": [{
                                "itemSectionRenderer": {
                                    "contents": [
                                        {
                                            "videoRenderer": {
                                                "videoId": "IimtbuqYIE8",
                                                "title": { "runs": [{ "text": "LIVE: NHK WORLD-JAPAN" }] },
                                                "ownerText": { "runs": [{ "text": "NHK WORLD" }] },
                                                "badges": [{ "metadataBadgeRenderer": { "label": "LIVE" } }],
                                                "viewCountText": { "runs": [{ "text": "120" }, { "text": " watching" }] }
                                            }
                                        },
                                        {
                                            "videoRenderer": {
                                                "videoId": "IimtbuqYIE8",
                                                "title": { "runs": [{ "text": "Duplicate Live Entry" }] },
                                                "badges": [{ "metadataBadgeRenderer": { "label": "LIVE" } }]
                                            }
                                        },
                                        {
                                            "videoRenderer": {
                                                "videoId": "bad-id",
                                                "title": { "runs": [{ "text": "Invalid ID" }] }
                                            }
                                        },
                                        {
                                            "videoRenderer": {
                                                "videoId": "Bv84rF2us58",
                                                "title": { "runs": [{ "text": "Football\nHighlights" }] },
                                                "ownerText": { "runs": [{ "text": "Sports Reel" }] },
                                                "lengthText": { "simpleText": "13:18" },
                                                "viewCountText": { "simpleText": "641,188 views" }
                                            }
                                        }
                                    ]
                                }
                            }]
                        }
                    }
                }
            }
        });

        let all = parse_youtube_search_response(&doc, false, 10);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].video_id, "IimtbuqYIE8");
        assert!(all[0].is_live);
        assert_eq!(all[0].duration_label, "LIVE");
        assert_eq!(all[0].meta, "120 watching");
        assert_eq!(all[1].video_id, "Bv84rF2us58");
        assert!(!all[1].is_live);
        assert_eq!(all[1].title, "FootballHighlights");
        assert_eq!(all[1].duration_label, "13:18");

        let live_only = parse_youtube_search_response(&doc, true, 10);
        assert_eq!(live_only.len(), 1);
        assert_eq!(live_only[0].video_id, "IimtbuqYIE8");
    }

    #[test]
    #[ignore = "Requires live network access to YouTube"]
    fn live_youtube_search_returns_playable_live_streams() {
        let results = search_youtube("japan news", true, None, 5)
            .expect("YouTube live search should succeed");
        assert!(!results.is_empty());
        assert!(results.iter().all(|r| r.is_live && is_valid_video_id(&r.video_id)));
        println!("Found {} live YouTube results:", results.len());
        for r in &results {
            println!("  [{}] {} — {} ({})", r.video_id, r.title, r.channel, r.meta);
        }
    }
}
