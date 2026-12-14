use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::time::{SystemTime, UNIX_EPOCH};

/// Dangerous libmpv / FFmpeg pseudo-protocols that must never be accepted from untrusted
/// playlists, manifests, or user stream URLs.
const DANGEROUS_SCHEMES: &[&str] = &[
    "edl",
    "avdevice",
    "lavfi",
    "memory",
    "fd",
    "fdclose",
    "hex",
    "data",
    "appending",
    "mf",
    "null",
    "slice",
    "archive",
    "pipe",
    "javascript",
    "vbscript",
    "smb",
];

/// Network streaming schemes permitted for IPTV playlists and "Open Network Stream".
const SAFE_NETWORK_SCHEMES: &[&str] = &[
    "http", "https", "rtsp", "rtsps", "rtmp", "rtmps", "mms", "mmsh", "mmst", "udp", "rtp", "srt",
];

/// Generate `num_bytes` of OS-backed cryptographically secure randomness as lowercase hex.
pub fn random_hex_token(num_bytes: usize) -> Result<String, String> {
    let mut bytes = vec![0u8; num_bytes];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("Failed to generate cryptographic random token: {e}"))?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(num_bytes * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok(out)
}

/// Generate a random `u64` from the OS CSPRNG (with a non-deterministic fallback if ever needed).
pub fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    if getrandom::getrandom(&mut buf).is_ok() {
        return u64::from_ne_bytes(buf);
    }
    let mut hasher = RandomState::new().build_hasher();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    hasher.write_u128(nanos);
    hasher.finish()
}

/// Constant-time byte slice equality check for bearer/proxy tokens.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Extract the lowercase URI scheme (if any), ignoring single-letter Windows drive paths like `C:\foo`.
pub fn extract_uri_scheme(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if let Some((scheme, _)) = trimmed.split_once("://") {
        if !scheme.is_empty()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Some(scheme.to_ascii_lowercase());
        }
    }
    // Also detect colon-only schemes like `javascript:...`, `data:...`, `file:...`, `edl:...`
    // while avoiding Windows drive letters (`C:\...` or `C:/...`).
    if let Some((prefix, rest)) = trimmed.split_once(':') {
        if prefix.len() >= 2
            && !rest.is_empty()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return Some(prefix.to_ascii_lowercase());
        }
    }
    None
}

/// Returns `true` if `uri` uses a dangerous mpv/FFmpeg pseudo-protocol or contains control chars.
pub fn is_dangerous_mpv_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    if trimmed.is_empty() || contains_control_chars(trimmed) {
        return true;
    }
    if let Some(scheme) = extract_uri_scheme(trimmed) {
        if DANGEROUS_SCHEMES.contains(&scheme.as_str()) {
            return true;
        }
    }
    false
}

/// Returns `true` if `uri` is a valid, safe network streaming URL (HTTP/S, RTSP/S, RTMP/S, etc.).
pub fn is_safe_network_stream_url(uri: &str) -> bool {
    let trimmed = uri.trim();
    if trimmed.is_empty() || contains_control_chars(trimmed) {
        return false;
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let scheme_low = scheme.to_ascii_lowercase();
    SAFE_NETWORK_SCHEMES.contains(&scheme_low.as_str())
}

/// Returns `true` if `uri` is a strictly valid `http://` or `https://` URL with no CR/LF/quotes/spaces.
pub fn is_safe_http_url(uri: &str) -> bool {
    let trimmed = uri.trim();
    if trimmed.is_empty()
        || contains_control_chars(trimmed)
        || trimmed.contains('"')
        || trimmed.chars().any(char::is_whitespace)
    {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    (low.starts_with("http://") && trimmed.len() > "http://".len())
        || (low.starts_with("https://") && trimmed.len() > "https://".len())
}

/// Sanitize a single HTTP header value (e.g. `User-Agent`) to eliminate CRLF/control-char injection.
pub fn sanitize_http_header_value(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| !c.is_control() && c != '\0')
        .take(1024)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Sanitize a URL-valued HTTP header (`Referer`, `Origin`) — requires `http://` or `https://`
/// and rejects commas, whitespace, quotes, and control characters so it is safe for both
/// `ureq` and libmpv's comma-delimited `http-header-fields`.
pub fn sanitize_http_url_header(raw: &str) -> Option<String> {
    let cleaned = sanitize_http_header_value(raw)?;
    if cleaned.contains(',') || !is_safe_http_url(&cleaned) {
        return None;
    }
    Some(cleaned)
}

/// Validate a proxy URL before passing it to `libmpv` (`http-proxy` and `ytdl-raw-options`).
/// Rejects commas, quotes, semicolons, whitespace, and control characters to prevent option injection.
pub fn validate_proxy_url(raw: &str) -> Result<String, String> {
    if contains_control_chars(raw) {
        return Err("Proxy URL contains control characters".to_string());
    }
    let trimmed = raw.trim();
    if !is_safe_http_url(trimmed) {
        return Err("Proxy URL must be a valid http:// or https:// URL".to_string());
    }
    if trimmed.contains(',') || trimmed.contains('\'') || trimmed.contains(';') {
        return Err("Proxy URL contains forbidden characters".to_string());
    }
    Ok(trimmed.to_string())
}

/// UTF-8-safe character truncation (never panics on multi-byte characters).
pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
    }
}

pub fn contains_control_chars(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || c == '\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_random_hex_tokens_and_compares_constant_time() {
        let t1 = random_hex_token(16).expect("CSPRNG token");
        let t2 = random_hex_token(16).expect("CSPRNG token");
        assert_eq!(t1.len(), 32);
        assert_ne!(t1, t2);
        assert!(constant_time_eq(t1.as_bytes(), t1.as_bytes()));
        assert!(!constant_time_eq(t1.as_bytes(), t2.as_bytes()));
        assert!(!constant_time_eq(b"short", b"longer"));
    }

    #[test]
    fn blocks_dangerous_mpv_schemes_and_allows_safe_streams() {
        assert!(is_dangerous_mpv_uri("edl://%10%secret.mkv"));
        assert!(is_dangerous_mpv_uri("avdevice://avfoundation:0"));
        assert!(is_dangerous_mpv_uri("lavfi://testsrc"));
        assert!(is_dangerous_mpv_uri("memory://abc"));
        assert!(is_dangerous_mpv_uri("fd://3"));
        assert!(is_dangerous_mpv_uri("https://example.com/a\r\nX-Inject: 1"));
        assert!(!is_dangerous_mpv_uri("https://example.com/live.m3u8"));
        assert!(!is_dangerous_mpv_uri("/Users/steven/Movies/demo.mkv"));
        assert!(!is_dangerous_mpv_uri(r"C:\Users\steven\Videos\demo.mp4"));

        assert!(is_safe_network_stream_url("https://example.com/live.m3u8"));
        assert!(is_safe_network_stream_url("rtsp://cam.local:554/stream"));
        assert!(!is_safe_network_stream_url("file:///etc/passwd"));
        assert!(!is_safe_network_stream_url("edl://foo"));
    }

    #[test]
    fn sanitizes_headers_and_proxy_urls() {
        assert_eq!(
            sanitize_http_header_value("Mozilla/5.0\r\nX-Evil: yes").as_deref(),
            Some("Mozilla/5.0X-Evil: yes")
        );
        assert_eq!(
            sanitize_http_url_header("https://mov3.co/"),
            Some("https://mov3.co/".to_string())
        );
        // Comma in Origin would inject extra headers in libmpv http-header-fields.
        assert_eq!(
            sanitize_http_url_header("https://mov3.co/,Cookie: session=stolen"),
            None
        );
        assert_eq!(sanitize_http_url_header("file:///etc/passwd"), None);

        assert!(validate_proxy_url("http://aeon:deadbeef@127.0.0.1:8080").is_ok());
        assert!(validate_proxy_url("http://127.0.0.1:8080,exec=calc").is_err());
        assert!(validate_proxy_url("http://127.0.0.1:8080\r\n").is_err());
        assert!(validate_proxy_url("http://127.0.0.1:8080/\r\nX-Inject: 1").is_err());
    }

    #[test]
    fn truncates_multibyte_utf8_without_panicking() {
        let jp = "テレビ東京 — ストリーム接続に失敗しました（エラーコード：403）さらに長いメッセージが続きます";
        let truncated = truncate_chars(jp, 12);
        assert!(truncated.ends_with('…'));
        assert_eq!(truncated.chars().count(), 13);
    }
}
