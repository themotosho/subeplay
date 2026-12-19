use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
use std::ptr;

use serde::{Deserialize, Serialize};

use super::ffi;
use crate::security;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum RtspTransport {
    Auto,
    #[default]
    Tcp,
    Udp,
    Http,
}

impl RtspTransport {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Tcp => "TCP (Reliable)",
            Self::Udp => "UDP (Low Latency)",
            Self::Http => "HTTP Tunnel",
        }
    }

    pub fn mpv_lavf_value(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Tcp => Some("rtsp_transport=tcp"),
            Self::Udp => Some("rtsp_transport=udp"),
            Self::Http => Some("rtsp_transport=http"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AspectOverride {
    #[default]
    Auto,
    Ratio16x9,
    Ratio4x3,
    Ratio21x9,
    Ratio1x1,
    Ratio9x16,
}

impl AspectOverride {
    pub const ALL: &'static [Self] = &[
        Self::Auto,
        Self::Ratio16x9,
        Self::Ratio4x3,
        Self::Ratio21x9,
        Self::Ratio1x1,
        Self::Ratio9x16,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Original)",
            Self::Ratio16x9 => "16:9",
            Self::Ratio4x3 => "4:3",
            Self::Ratio21x9 => "21:9 (Ultrawide)",
            Self::Ratio1x1 => "1:1 (Square)",
            Self::Ratio9x16 => "9:16 (Vertical)",
        }
    }

    pub fn mpv_value(self) -> &'static str {
        match self {
            Self::Auto => "-2",
            Self::Ratio16x9 => "16:9",
            Self::Ratio4x3 => "4:3",
            Self::Ratio21x9 => "21:9",
            Self::Ratio1x1 => "1:1",
            Self::Ratio9x16 => "9:16",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DeinterlaceMode {
    #[default]
    Auto,
    On,
    Off,
}

impl DeinterlaceMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::On => "On",
            Self::Off => "Off",
        }
    }

    pub fn mpv_value(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "yes",
            Self::Off => "no",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HwdecMode {
    #[default]
    AutoSafe,
    Software,
}

impl HwdecMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::AutoSafe => "Auto Hardware (Safe)",
            Self::Software => "Software (CPU)",
        }
    }

    pub fn mpv_value(self) -> &'static str {
        match self {
            Self::AutoSafe => "auto-safe",
            Self::Software => "no",
        }
    }
}

pub const DEFAULT_BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Default)]
pub struct StreamHeaders {
    pub user_agent: Option<String>,
    pub referrer: Option<String>,
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkOptions {
    pub cache_secs: f64,
    pub rtsp_transport: RtspTransport,
    pub user_agent: String,
    pub ytdl_enabled: bool,
}

impl Default for NetworkOptions {
    fn default() -> Self {
        Self {
            cache_secs: 15.0,
            rtsp_transport: RtspTransport::Tcp,
            user_agent: String::new(),
            ytdl_enabled: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditionInfo {
    pub id: i64,
    pub title: Option<String>,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

impl EditionInfo {
    pub fn display_label(&self) -> String {
        // For MPEG-TS / DVB / ATSC / HDHomeRun multi-program feeds, mpv populates service_name.
        if let Some(svc) = self
            .metadata
            .get("service_name")
            .filter(|s| !s.trim().is_empty())
        {
            if let Some(prov) = self
                .metadata
                .get("service_provider")
                .filter(|s| !s.trim().is_empty())
            {
                return format!("Ch {} — {} ({})", self.id + 1, svc.trim(), prov.trim());
            }
            return format!("Ch {} — {}", self.id + 1, svc.trim());
        }

        if let Some(title) = &self.title {
            if !title.trim().is_empty() {
                return format!("#{} {}", self.id + 1, title.trim());
            }
        }

        format!("Channel / Program #{}", self.id + 1)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct MpvPlaylistEntry {
    pub filename: String,
    pub title: Option<String>,
    #[serde(default)]
    pub current: bool,
    #[serde(default)]
    pub playing: bool,
}

impl MpvPlaylistEntry {
    pub fn display_label(&self, idx: usize) -> String {
        if let Some(t) = &self.title {
            if !t.trim().is_empty() {
                return t.trim().to_string();
            }
        }
        let clean = self.filename.split('?').next().unwrap_or(&self.filename);
        if let Some(seg) = clean.rsplit('/').find(|s| !s.is_empty()) {
            if !seg.contains(':') {
                return seg.to_string();
            }
        }
        format!("Channel {}", idx + 1)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TrackInfo {
    pub id: i64,
    #[serde(rename = "type")]
    pub track_type: String,
    pub title: Option<String>,
    pub lang: Option<String>,
    pub codec: Option<String>,
    #[serde(default)]
    pub selected: bool,
    #[serde(default)]
    pub external: bool,
    #[serde(rename = "demux-w")]
    pub demux_w: Option<i64>,
    #[serde(rename = "demux-h")]
    pub demux_h: Option<i64>,
    #[serde(rename = "demux-fps")]
    pub demux_fps: Option<f64>,
    #[serde(rename = "demux-bitrate")]
    pub demux_bitrate: Option<i64>,
    #[serde(rename = "hls-bitrate")]
    pub hls_bitrate: Option<i64>,
    #[serde(rename = "demux-channels")]
    pub demux_channels: Option<String>,
    #[serde(rename = "demux-samplerate")]
    pub demux_samplerate: Option<i64>,
    #[serde(rename = "program-id")]
    pub program_id: Option<i64>,
    #[serde(default)]
    pub metadata: HashMap<String, String>,
}

impl TrackInfo {
    pub fn display_label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(svc) = self
            .metadata
            .get("service_name")
            .filter(|s| !s.trim().is_empty())
        {
            parts.push(svc.trim().to_string());
        } else if let Some(title) = &self.title {
            if !title.is_empty() {
                parts.push(title.clone());
            }
        }

        if self.track_type == "video" {
            if let (Some(w), Some(h)) = (self.demux_w, self.demux_h) {
                if w > 0 && h > 0 {
                    parts.push(format!("{w}×{h}"));
                }
            }
            if let Some(fps) = self.demux_fps {
                if fps > 0.5 {
                    parts.push(format!("{:.0}fps", fps.round()));
                }
            }
            if let Some(br) = self.hls_bitrate.or(self.demux_bitrate) {
                if br >= 1_000_000 {
                    parts.push(format!("{:.1} Mbps", br as f64 / 1_000_000.0));
                } else if br >= 1_000 {
                    parts.push(format!("{} kbps", br / 1_000));
                }
            }
        }

        if let Some(lang) = &self.lang {
            if !lang.is_empty() {
                parts.push(format!("[{}]", lang.to_uppercase()));
            }
        }
        if let Some(codec) = &self.codec {
            if !codec.is_empty() {
                parts.push(codec.to_uppercase());
            }
        }
        if self.track_type == "audio" {
            if let Some(ch) = &self.demux_channels {
                if !ch.is_empty() {
                    parts.push(ch.clone());
                }
            }
            if let Some(sr) = self.demux_samplerate {
                if sr > 0 {
                    parts.push(format!("{}kHz", sr / 1000));
                }
            }
        }
        if let Some(pid) = self.program_id {
            if self.track_type == "video" {
                parts.push(format!("Prog {pid}"));
            }
        }
        if self.external {
            parts.push("(external)".to_string());
        }
        if parts.is_empty() {
            format!("Track #{}", self.id)
        } else {
            format!("#{} {}", self.id, parts.join(" • "))
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlaybackState {
    pub is_loaded: bool,
    pub is_loading: bool,
    pub paused: bool,
    pub time_pos: f64,
    pub duration: f64,
    pub volume: f64,
    pub mute: bool,
    pub speed: f64,
    pub eof_reached: bool,
    pub buffering: bool,
    pub cache_percent: Option<i64>,
    pub cache_duration: f64,
    pub media_title: String,
    pub filename: String,
    pub video_width: i64,
    pub video_height: i64,
    pub video_fps: f64,
    pub video_codec: String,
    pub video_pixfmt: String,
    pub video_primaries: String,
    pub audio_codec: String,
    pub hwdec_current: String,
    pub aspect_override: AspectOverride,
    pub rotation: i64,
    pub fill_crop: bool,
    pub deinterlace: DeinterlaceMode,
    pub hwdec_mode: HwdecMode,
    pub tracks: Vec<TrackInfo>,
    pub editions: Vec<EditionInfo>,
    pub current_edition: Option<i64>,
    pub mpv_playlist: Vec<MpvPlaylistEntry>,
    pub mpv_playlist_pos: Option<usize>,
    pub last_error: Option<String>,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            is_loaded: false,
            is_loading: false,
            paused: false,
            time_pos: 0.0,
            duration: 0.0,
            volume: 100.0,
            mute: false,
            speed: 1.0,
            eof_reached: false,
            buffering: false,
            cache_percent: None,
            cache_duration: 0.0,
            media_title: String::new(),
            filename: String::new(),
            video_width: 0,
            video_height: 0,
            video_fps: 0.0,
            video_codec: String::new(),
            video_pixfmt: String::new(),
            video_primaries: String::new(),
            audio_codec: String::new(),
            hwdec_current: String::new(),
            aspect_override: AspectOverride::Auto,
            rotation: 0,
            fill_crop: false,
            deinterlace: DeinterlaceMode::Auto,
            hwdec_mode: HwdecMode::AutoSafe,
            tracks: Vec::new(),
            editions: Vec::new(),
            current_edition: None,
            mpv_playlist: Vec::new(),
            mpv_playlist_pos: None,
            last_error: None,
        }
    }
}

impl PlaybackState {
    pub fn is_live_stream(&self) -> bool {
        self.is_loaded && self.duration <= 0.1
    }

    pub fn is_hdr(&self) -> bool {
        matches!(
            self.video_primaries.as_str(),
            "bt.2020" | "dci-p3" | "display-p3"
        )
    }

    pub fn video_tracks(&self) -> Vec<&TrackInfo> {
        self.tracks.iter().filter(|t| t.track_type == "video").collect()
    }

    pub fn audio_tracks(&self) -> Vec<&TrackInfo> {
        self.tracks.iter().filter(|t| t.track_type == "audio").collect()
    }

    pub fn subtitle_tracks(&self) -> Vec<&TrackInfo> {
        self.tracks.iter().filter(|t| t.track_type == "sub").collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerEvent {
    EndOfFile,
    FileLoaded,
    VideoReconfig,
    Error(String),
}

// Property observation userdata keys.
const PROP_PAUSE: u64 = 1;
const PROP_TIME_POS: u64 = 2;
const PROP_DURATION: u64 = 3;
const PROP_VOLUME: u64 = 4;
const PROP_MUTE: u64 = 5;
const PROP_SPEED: u64 = 6;
const PROP_EOF: u64 = 7;
const PROP_PAUSED_FOR_CACHE: u64 = 8;
const PROP_CACHE_BUFFERING: u64 = 9;
const PROP_DEMUXER_CACHE_DUR: u64 = 10;
const PROP_MEDIA_TITLE: u64 = 11;
const PROP_FILENAME: u64 = 12;
const PROP_VIDEO_W: u64 = 13;
const PROP_VIDEO_H: u64 = 14;
const PROP_VIDEO_CODEC: u64 = 15;
const PROP_AUDIO_CODEC: u64 = 16;
const PROP_TRACK_LIST: u64 = 17;
const PROP_VIDEO_FPS: u64 = 18;
const PROP_VIDEO_PIXFMT: u64 = 19;
const PROP_VIDEO_PRIMARIES: u64 = 20;
const PROP_HWDEC_CURRENT: u64 = 21;
const PROP_EDITION_COUNT: u64 = 22;
const PROP_CURRENT_EDITION: u64 = 23;
const PROP_PLAYLIST_COUNT: u64 = 24;
const PROP_PLAYLIST_POS: u64 = 25;

pub struct MpvPlayer {
    handle: *mut ffi::mpv_handle,
    pub state: PlaybackState,
    destroyed: bool,
    file_loaded_since_start: bool,
    recent_logs: Vec<String>,
}

// libmpv guarantees mpv_handle is thread-safe for client API usage.
unsafe impl Send for MpvPlayer {}

impl MpvPlayer {
    pub fn new(initial_volume: f64, net_opts: &NetworkOptions) -> Result<Self, String> {
        ffi::ensure_c_numeric_locale();

        let handle = unsafe { ffi::mpv_create() };
        if handle.is_null() {
            return Err("Failed to allocate mpv handle".to_string());
        }

        let mut player = Self {
            handle,
            state: PlaybackState {
                volume: initial_volume.clamp(0.0, 150.0),
                ..Default::default()
            },
            destroyed: false,
            file_loaded_since_start: false,
            recent_logs: Vec::new(),
        };

        // Security hardening: disable ambient mpv user configs, Lua/JS auto-scripts, and unsafe playlists.
        player.set_option_string("config", "no").ok();
        player.set_option_string("load-scripts", "no").ok();
        player.set_option_string("load-unsafe-playlists", "no").ok();

        // Core video/audio rendering & timing options.
        player.set_option_string("vo", "libmpv")?;
        player.set_option_string("video-timing-offset", "0").ok();
        player.set_option_string("hwdec", "auto-safe").ok();
        player.set_option_string("vd-lavc-threads", "0").ok();
        player.set_option_string("keep-open", "yes").ok();
        player.set_option_string("keepaspect", "yes").ok();
        player.set_option_string("osc", "no").ok();
        player.set_option_string("osd-level", "0").ok();

        // Format, color space, HDR, interlaced & scaling fidelity across all resolutions.
        player.set_option_string("tone-mapping", "auto").ok();
        player.set_option_string("hdr-compute-peak", "auto").ok();
        player.set_option_string("dither-depth", "auto").ok();
        player.set_option_string("deinterlace", "auto").ok();
        player.set_option_string("blend-subtitles", "no").ok();
        player.set_option_string("sub-auto", "fuzzy").ok();
        player.set_option_string("sub-ass", "yes").ok();
        player.set_option_string("sub-fix-timing", "yes").ok();

        // Audio format compatibility & volume range (0-150% like VLC).
        player.set_option_string("audio-channels", "auto-safe").ok();
        player.set_option_string("audio-pitch-correction", "yes").ok();
        player.set_option_string("volume-max", "150").ok();
        player
            .set_option_string("volume", &format!("{:.0}", initial_volume.clamp(0.0, 150.0)))
            .ok();

        // Streaming & network robustness options.
        player.set_option_string("cache", "yes").ok();
        player.set_option_string("demuxer-max-bytes", "150MiB").ok();
        player.set_option_string("demuxer-max-back-bytes", "50MiB").ok();
        player.set_option_string("network-timeout", "15").ok();
        player
            .set_option_string(
                "stream-lavf-o",
                "reconnect=1,reconnect_streamed=1,reconnect_on_network_error=1,reconnect_delay_max=4",
            )
            .ok();
        player.apply_network_options_before_init(net_opts);

        let rc = unsafe { ffi::mpv_initialize(player.handle) };
        if rc < 0 {
            let msg = ffi::error_string(rc);
            player.destroy();
            return Err(format!("mpv_initialize failed: {msg}"));
        }

        if let Ok(lvl) = CString::new("warn") {
            unsafe {
                ffi::mpv_request_log_messages(player.handle, lvl.as_ptr());
            }
        }
        player.observe_all_properties();
        Ok(player)
    }

    pub fn raw_handle(&self) -> *mut ffi::mpv_handle {
        self.handle
    }

    fn apply_network_options_before_init(&self, opts: &NetworkOptions) {
        self.set_option_string("cache-secs", &format!("{:.1}", opts.cache_secs.clamp(1.0, 120.0)))
            .ok();
        self.set_option_string("ytdl", if opts.ytdl_enabled { "yes" } else { "no" })
            .ok();
        let ua = security::sanitize_http_header_value(&opts.user_agent)
            .unwrap_or_else(|| DEFAULT_BROWSER_USER_AGENT.to_string());
        self.set_option_string("user-agent", &ua).ok();
    }

    pub fn apply_stream_options(
        &self,
        uri: &str,
        opts: &NetworkOptions,
        headers: Option<&StreamHeaders>,
    ) {
        self.set_property_string("cache-secs", &format!("{:.1}", opts.cache_secs.clamp(1.0, 120.0)))
            .ok();

        let lower = uri.trim().to_ascii_lowercase();
        let is_rtsp = lower.starts_with("rtsp://") || lower.starts_with("rtsps://");
        let is_direct_manifest = lower.contains(".m3u8")
            || lower.contains(".mpd")
            || lower.contains(".ts")
            || lower.contains("format=m3u8")
            || lower.contains("format=mpd");

        // Disable yt-dlp hook for direct HLS/DASH/TS streams so failed channels report immediately.
        let use_ytdl = opts.ytdl_enabled && !is_direct_manifest && !is_rtsp;
        self.set_property_string("ytdl", if use_ytdl { "yes" } else { "no" })
            .ok();

        // Only apply rtsp_transport demuxer option on RTSP URLs so HLS/DASH demuxers aren't disturbed.
        if is_rtsp {
            if let Some(lavf) = opts.rtsp_transport.mpv_lavf_value() {
                self.set_property_string("demuxer-lavf-o", lavf).ok();
            } else {
                self.set_property_string("demuxer-lavf-o", "").ok();
            }
        } else {
            self.set_property_string("demuxer-lavf-o", "").ok();
        }

        // Per-channel User-Agent -> user setting -> realistic browser UA (sanitized against CRLF injection).
        let channel_ua = headers
            .and_then(|h| h.user_agent.as_deref())
            .and_then(security::sanitize_http_header_value);
        let user_ua = security::sanitize_http_header_value(&opts.user_agent);
        let effective_ua = channel_ua
            .or(user_ua)
            .unwrap_or_else(|| DEFAULT_BROWSER_USER_AGENT.to_string());
        self.set_property_string("user-agent", &effective_ua).ok();

        // Per-channel Referer (strict http/https URL, always reset so previous channel headers never leak).
        let referrer = headers
            .and_then(|h| h.referrer.as_deref())
            .and_then(security::sanitize_http_url_header)
            .unwrap_or_default();
        self.set_property_string("referrer", &referrer).ok();

        // Per-channel Origin header if valid http/https URL without commas or CRLF (cleared otherwise).
        let origin = headers
            .and_then(|h| h.origin.as_deref())
            .and_then(security::sanitize_http_url_header);
        if let Some(orig) = origin {
            self.set_property_string("http-header-fields", &format!("Origin: {orig}"))
                .ok();
        } else {
            self.set_property_string("http-header-fields", "").ok();
        }
    }

    /// Route libmpv / FFmpeg and yt-dlp network traffic through the local VPN proxy bridge
    /// (e.g. `http://sube:<token>@127.0.0.1:<port>`), or clear the proxy when disconnected.
    pub fn set_http_proxy(&self, proxy_url: Option<&str>) {
        match proxy_url.and_then(|raw| security::validate_proxy_url(raw).ok()) {
            Some(url) => {
                self.set_property_string("http-proxy", &url).ok();
                self.set_property_string("ytdl-raw-options", &format!("proxy={url}"))
                    .ok();
            }
            None => {
                self.set_property_string("http-proxy", "").ok();
                self.set_property_string("ytdl-raw-options", "").ok();
            }
        }
    }

    fn observe_all_properties(&self) {
        self.observe("pause", PROP_PAUSE, ffi::MPV_FORMAT_FLAG);
        self.observe("time-pos", PROP_TIME_POS, ffi::MPV_FORMAT_DOUBLE);
        self.observe("duration", PROP_DURATION, ffi::MPV_FORMAT_DOUBLE);
        self.observe("volume", PROP_VOLUME, ffi::MPV_FORMAT_DOUBLE);
        self.observe("mute", PROP_MUTE, ffi::MPV_FORMAT_FLAG);
        self.observe("speed", PROP_SPEED, ffi::MPV_FORMAT_DOUBLE);
        self.observe("eof-reached", PROP_EOF, ffi::MPV_FORMAT_FLAG);
        self.observe("paused-for-cache", PROP_PAUSED_FOR_CACHE, ffi::MPV_FORMAT_FLAG);
        self.observe("cache-buffering-state", PROP_CACHE_BUFFERING, ffi::MPV_FORMAT_INT64);
        self.observe("demuxer-cache-duration", PROP_DEMUXER_CACHE_DUR, ffi::MPV_FORMAT_DOUBLE);
        self.observe("media-title", PROP_MEDIA_TITLE, ffi::MPV_FORMAT_STRING);
        self.observe("filename", PROP_FILENAME, ffi::MPV_FORMAT_STRING);
        self.observe("video-params/w", PROP_VIDEO_W, ffi::MPV_FORMAT_INT64);
        self.observe("video-params/h", PROP_VIDEO_H, ffi::MPV_FORMAT_INT64);
        self.observe("container-fps", PROP_VIDEO_FPS, ffi::MPV_FORMAT_DOUBLE);
        self.observe("video-codec", PROP_VIDEO_CODEC, ffi::MPV_FORMAT_STRING);
        self.observe("video-params/pixelformat", PROP_VIDEO_PIXFMT, ffi::MPV_FORMAT_STRING);
        self.observe("video-params/primaries", PROP_VIDEO_PRIMARIES, ffi::MPV_FORMAT_STRING);
        self.observe("audio-codec-name", PROP_AUDIO_CODEC, ffi::MPV_FORMAT_STRING);
        self.observe("hwdec-current", PROP_HWDEC_CURRENT, ffi::MPV_FORMAT_STRING);
        self.observe("track-list/count", PROP_TRACK_LIST, ffi::MPV_FORMAT_INT64);
        self.observe("edition-list/count", PROP_EDITION_COUNT, ffi::MPV_FORMAT_INT64);
        self.observe("current-edition", PROP_CURRENT_EDITION, ffi::MPV_FORMAT_INT64);
        self.observe("playlist-count", PROP_PLAYLIST_COUNT, ffi::MPV_FORMAT_INT64);
        self.observe("playlist-pos", PROP_PLAYLIST_POS, ffi::MPV_FORMAT_INT64);
    }

    fn observe(&self, name: &str, userdata: u64, format: c_int) {
        if self.handle.is_null() {
            return;
        }
        if let Ok(c_name) = CString::new(name) {
            unsafe {
                ffi::mpv_observe_property(self.handle, userdata, c_name.as_ptr(), format);
            }
        }
    }

    pub fn set_option_string(&self, name: &str, value: &str) -> Result<(), String> {
        if self.handle.is_null() {
            return Err("mpv handle is closed".to_string());
        }
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let c_val = CString::new(value).map_err(|e| e.to_string())?;
        let rc = unsafe { ffi::mpv_set_option_string(self.handle, c_name.as_ptr(), c_val.as_ptr()) };
        if rc < 0 {
            Err(ffi::error_string(rc))
        } else {
            Ok(())
        }
    }

    pub fn set_property_string(&self, name: &str, value: &str) -> Result<(), String> {
        if self.handle.is_null() {
            return Err("mpv handle is closed".to_string());
        }
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let c_val = CString::new(value).map_err(|e| e.to_string())?;
        let rc =
            unsafe { ffi::mpv_set_property_string(self.handle, c_name.as_ptr(), c_val.as_ptr()) };
        if rc < 0 {
            Err(ffi::error_string(rc))
        } else {
            Ok(())
        }
    }

    pub fn set_property_flag(&self, name: &str, value: bool) -> Result<(), String> {
        if self.handle.is_null() {
            return Err("mpv handle is closed".to_string());
        }
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let mut flag: c_int = if value { 1 } else { 0 };
        let rc = unsafe {
            ffi::mpv_set_property(
                self.handle,
                c_name.as_ptr(),
                ffi::MPV_FORMAT_FLAG,
                &mut flag as *mut c_int as *mut c_void,
            )
        };
        if rc < 0 {
            Err(ffi::error_string(rc))
        } else {
            Ok(())
        }
    }

    pub fn set_property_double(&self, name: &str, mut value: f64) -> Result<(), String> {
        if self.handle.is_null() {
            return Err("mpv handle is closed".to_string());
        }
        if !value.is_finite() {
            return Err(format!("Non-finite float value for mpv property '{name}'"));
        }
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let rc = unsafe {
            ffi::mpv_set_property(
                self.handle,
                c_name.as_ptr(),
                ffi::MPV_FORMAT_DOUBLE,
                &mut value as *mut f64 as *mut c_void,
            )
        };
        if rc < 0 {
            Err(ffi::error_string(rc))
        } else {
            Ok(())
        }
    }

    pub fn set_property_i64(&self, name: &str, mut value: i64) -> Result<(), String> {
        if self.handle.is_null() {
            return Err("mpv handle is closed".to_string());
        }
        let c_name = CString::new(name).map_err(|e| e.to_string())?;
        let rc = unsafe {
            ffi::mpv_set_property(
                self.handle,
                c_name.as_ptr(),
                ffi::MPV_FORMAT_INT64,
                &mut value as *mut i64 as *mut c_void,
            )
        };
        if rc < 0 {
            Err(ffi::error_string(rc))
        } else {
            Ok(())
        }
    }

    pub fn get_property_string(&self, name: &str) -> Option<String> {
        if self.handle.is_null() {
            return None;
        }
        let c_name = CString::new(name).ok()?;
        let ptr = unsafe { ffi::mpv_get_property_string(self.handle, c_name.as_ptr()) };
        if ptr.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() };
        unsafe { ffi::mpv_free(ptr as *mut c_void) };
        Some(s)
    }

    pub fn command_async(&self, args: &[&str]) -> Result<(), String> {
        if self.handle.is_null() {
            return Err("mpv handle is closed".to_string());
        }
        let c_strings: Result<Vec<CString>, _> = args.iter().map(|s| CString::new(*s)).collect();
        let c_strings = c_strings.map_err(|e| e.to_string())?;
        let mut ptrs: Vec<*const c_char> = c_strings.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let rc = unsafe { ffi::mpv_command_async(self.handle, 0, ptrs.as_ptr()) };
        if rc < 0 {
            Err(ffi::error_string(rc))
        } else {
            Ok(())
        }
    }

    pub fn load_media(&mut self, uri: &str) -> Result<(), String> {
        if security::is_dangerous_mpv_uri(uri) {
            return Err("Blocked unsupported or unsafe media URI scheme".to_string());
        }
        self.state.last_error = None;
        self.state.is_loading = true;
        self.file_loaded_since_start = false;
        self.recent_logs.clear();
        self.state.eof_reached = false;
        self.state.buffering = false;
        self.state.cache_percent = None;
        self.state.time_pos = 0.0;
        self.state.duration = 0.0;
        self.state.video_width = 0;
        self.state.video_height = 0;
        self.state.video_fps = 0.0;
        self.state.video_pixfmt.clear();
        self.state.video_primaries.clear();
        self.state.tracks.clear();
        self.state.editions.clear();
        self.state.current_edition = None;
        self.state.mpv_playlist.clear();
        self.state.mpv_playlist_pos = None;
        // Reset edition to auto when loading a new stream so old edition IDs don't carry over.
        self.set_property_string("edition", "auto").ok();
        self.set_property_flag("pause", false).ok();
        self.command_async(&["loadfile", uri, "replace"])
    }

    pub fn stop(&mut self) {
        self.command_async(&["stop"]).ok();
        self.state.is_loaded = false;
        self.state.is_loading = false;
        self.state.paused = false;
        self.state.buffering = false;
        self.state.time_pos = 0.0;
        self.state.duration = 0.0;
        self.state.cache_duration = 0.0;
        self.state.cache_percent = None;
        self.state.media_title.clear();
        self.state.filename.clear();
        self.state.video_width = 0;
        self.state.video_height = 0;
        self.state.video_fps = 0.0;
        self.state.video_pixfmt.clear();
        self.state.video_primaries.clear();
        self.state.tracks.clear();
        self.state.editions.clear();
        self.state.current_edition = None;
        self.state.mpv_playlist.clear();
        self.state.mpv_playlist_pos = None;
    }

    pub fn toggle_pause(&mut self) {
        if self.state.eof_reached {
            self.seek_absolute(0.0);
            self.set_pause(false);
        } else {
            self.set_pause(!self.state.paused);
        }
    }

    pub fn set_pause(&mut self, pause: bool) {
        self.state.paused = pause;
        self.set_property_flag("pause", pause).ok();
    }

    pub fn seek_absolute(&mut self, seconds: f64) {
        if !seconds.is_finite() {
            return;
        }
        let clamped = seconds.max(0.0);
        self.state.time_pos = clamped;
        self.command_async(&["seek", &format!("{clamped:.3}"), "absolute"]).ok();
    }

    pub fn seek_relative(&mut self, delta_seconds: f64) {
        if !delta_seconds.is_finite() {
            return;
        }
        self.command_async(&["seek", &format!("{delta_seconds:.3}"), "relative"]).ok();
    }

    pub fn frame_step(&mut self) {
        self.command_async(&["frame-step"]).ok();
    }

    pub fn frame_back_step(&mut self) {
        self.command_async(&["frame-back-step"]).ok();
    }

    pub fn set_volume(&mut self, volume: f64) {
        if !volume.is_finite() {
            return;
        }
        let clamped = volume.clamp(0.0, 150.0);
        self.state.volume = clamped;
        self.set_property_double("volume", clamped).ok();
    }

    pub fn toggle_mute(&mut self) {
        let next = !self.state.mute;
        self.state.mute = next;
        self.set_property_flag("mute", next).ok();
    }

    pub fn set_speed(&mut self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        let clamped = speed.clamp(0.25, 4.0);
        self.state.speed = clamped;
        self.set_property_double("speed", clamped).ok();
    }

    pub fn set_aspect_override(&mut self, aspect: AspectOverride) {
        self.state.aspect_override = aspect;
        self.set_property_string("video-aspect-override", aspect.mpv_value()).ok();
    }

    pub fn set_rotation(&mut self, degrees: i64) {
        let normalized = degrees.rem_euclid(360);
        self.state.rotation = normalized;
        self.set_property_string("video-rotate", &normalized.to_string()).ok();
    }

    pub fn set_fill_crop(&mut self, fill: bool) {
        self.state.fill_crop = fill;
        self.set_property_double("panscan", if fill { 1.0 } else { 0.0 }).ok();
    }

    pub fn set_deinterlace(&mut self, mode: DeinterlaceMode) {
        self.state.deinterlace = mode;
        self.set_property_string("deinterlace", mode.mpv_value()).ok();
    }

    pub fn set_hwdec_mode(&mut self, mode: HwdecMode) {
        self.state.hwdec_mode = mode;
        self.set_property_string("hwdec", mode.mpv_value()).ok();
    }

    /// Switch channel/program/variant inside a multi-program MPEG-TS or multi-variant HLS/DASH stream.
    pub fn set_edition(&mut self, id: i64) {
        self.state.current_edition = Some(id);
        self.set_property_string("edition", &id.to_string()).ok();
        self.refresh_tracks();
        self.refresh_editions();
    }

    /// Switch active video track (for multi-camera / multi-angle streams).
    pub fn set_video_track(&mut self, id: Option<i64>) {
        match id {
            Some(tid) => {
                self.set_property_string("vid", &tid.to_string()).ok();
            }
            None => {
                self.set_property_string("vid", "no").ok();
            }
        }
        self.refresh_tracks();
    }

    pub fn set_audio_track(&mut self, id: Option<i64>) {
        match id {
            Some(tid) => {
                self.set_property_string("aid", &tid.to_string()).ok();
            }
            None => {
                self.set_property_string("aid", "no").ok();
            }
        }
        self.refresh_tracks();
    }

    pub fn set_subtitle_track(&mut self, id: Option<i64>) {
        match id {
            Some(tid) => {
                self.set_property_string("sid", &tid.to_string()).ok();
            }
            None => {
                self.set_property_string("sid", "no").ok();
            }
        }
        self.refresh_tracks();
    }

    /// Switch active entry inside an mpv-expanded network playlist (XSPF/ASX/PLS/yt-dlp playlist).
    pub fn set_mpv_playlist_pos(&mut self, pos: usize) {
        self.state.mpv_playlist_pos = Some(pos);
        self.set_property_i64("playlist-pos", pos as i64).ok();
    }

    pub fn add_subtitle_file(&mut self, path: &Path) -> Result<(), String> {
        let s = path.to_string_lossy();
        self.command_async(&["sub-add", &s, "select"])
    }

    pub fn refresh_tracks(&mut self) {
        if let Some(json) = self.get_property_string("track-list") {
            if let Ok(tracks) = serde_json::from_str::<Vec<TrackInfo>>(&json) {
                self.state.tracks = tracks;
            }
        }
    }

    pub fn refresh_editions(&mut self) {
        if let Some(json) = self.get_property_string("edition-list") {
            if let Ok(editions) = serde_json::from_str::<Vec<EditionInfo>>(&json) {
                self.state.editions = editions;
            }
        }
        if let Some(cur_str) = self.get_property_string("current-edition") {
            if let Ok(id) = cur_str.parse::<i64>() {
                self.state.current_edition = if id >= 0 { Some(id) } else { None };
            }
        }
    }

    pub fn refresh_mpv_playlist(&mut self) {
        if let Some(json) = self.get_property_string("playlist") {
            if let Ok(entries) = serde_json::from_str::<Vec<MpvPlaylistEntry>>(&json) {
                if entries.len() > 1 {
                    self.state.mpv_playlist_pos = entries.iter().position(|e| e.current || e.playing);
                    self.state.mpv_playlist = entries;
                } else {
                    self.state.mpv_playlist.clear();
                    self.state.mpv_playlist_pos = None;
                }
            }
        }
    }

    pub fn poll_events(&mut self) -> Vec<PlayerEvent> {
        if self.handle.is_null() {
            return Vec::new();
        }
        let mut events = Vec::new();
        let mut should_refresh_tracks = false;
        let mut should_refresh_editions = false;
        let mut should_refresh_playlist = false;

        loop {
            let ev_ptr = unsafe { ffi::mpv_wait_event(self.handle, 0.0) };
            if ev_ptr.is_null() {
                break;
            }
            let ev = unsafe { &*ev_ptr };
            if ev.event_id == ffi::MPV_EVENT_NONE {
                break;
            }

            match ev.event_id {
                ffi::MPV_EVENT_LOG_MESSAGE => {
                    if !ev.data.is_null() {
                        let log = unsafe { &*(ev.data as *const ffi::mpv_event_log_message) };
                        if !log.text.is_null() {
                            let text = unsafe { CStr::from_ptr(log.text) }
                                .to_string_lossy()
                                .trim()
                                .to_string();
                            if !text.is_empty() {
                                if self.recent_logs.len() >= 24 {
                                    self.recent_logs.remove(0);
                                }
                                self.recent_logs.push(text);
                            }
                        }
                    }
                }
                ffi::MPV_EVENT_START_FILE => {
                    self.state.is_loading = true;
                    self.state.last_error = None;
                    self.file_loaded_since_start = false;
                    self.recent_logs.clear();
                }
                ffi::MPV_EVENT_FILE_LOADED => {
                    self.file_loaded_since_start = true;
                    self.state.is_loaded = true;
                    self.state.is_loading = false;
                    self.state.eof_reached = false;
                    self.state.last_error = None;
                    should_refresh_tracks = true;
                    should_refresh_editions = true;
                    should_refresh_playlist = true;
                    events.push(PlayerEvent::FileLoaded);
                }
                ffi::MPV_EVENT_END_FILE => {
                    self.state.is_loading = false;
                    self.state.buffering = false;
                    if !ev.data.is_null() {
                        let end = unsafe { &*(ev.data as *const ffi::mpv_event_end_file) };
                        match end.reason {
                            ffi::MPV_END_FILE_REASON_EOF => {
                                if !self.file_loaded_since_start {
                                    let msg = self.summarize_stream_error(end.error);
                                    self.state.last_error = Some(msg.clone());
                                    self.state.is_loaded = false;
                                    events.push(PlayerEvent::Error(msg));
                                } else {
                                    self.state.eof_reached = true;
                                    events.push(PlayerEvent::EndOfFile);
                                }
                            }
                            ffi::MPV_END_FILE_REASON_REDIRECT => {
                                should_refresh_playlist = true;
                            }
                            ffi::MPV_END_FILE_REASON_ERROR => {
                                let msg = self.summarize_stream_error(end.error);
                                self.state.last_error = Some(msg.clone());
                                self.state.is_loaded = false;
                                events.push(PlayerEvent::Error(msg));
                            }
                            _ => {}
                        }
                    }
                }
                ffi::MPV_EVENT_IDLE => {
                    self.state.is_loading = false;
                    self.state.buffering = false;
                }
                ffi::MPV_EVENT_VIDEO_RECONFIG => {
                    should_refresh_tracks = true;
                    should_refresh_editions = true;
                    events.push(PlayerEvent::VideoReconfig);
                }
                ffi::MPV_EVENT_AUDIO_RECONFIG => {
                    should_refresh_tracks = true;
                }
                ffi::MPV_EVENT_PROPERTY_CHANGE if !ev.data.is_null() => {
                    let prop = unsafe { &*(ev.data as *const ffi::mpv_event_property) };
                    self.handle_property_change(
                        ev.reply_userdata,
                        prop,
                        &mut should_refresh_tracks,
                        &mut should_refresh_editions,
                        &mut should_refresh_playlist,
                    );
                }
                _ => {}
            }
        }

        if should_refresh_tracks {
            self.refresh_tracks();
        }
        if should_refresh_editions {
            self.refresh_editions();
        }
        if should_refresh_playlist {
            self.refresh_mpv_playlist();
        }

        events
    }

    fn handle_property_change(
        &mut self,
        key: u64,
        prop: &ffi::mpv_event_property,
        should_refresh_tracks: &mut bool,
        should_refresh_editions: &mut bool,
        should_refresh_playlist: &mut bool,
    ) {
        if prop.data.is_null() || prop.format == ffi::MPV_FORMAT_NONE {
            match key {
                PROP_CACHE_BUFFERING => self.state.cache_percent = None,
                PROP_DEMUXER_CACHE_DUR => self.state.cache_duration = 0.0,
                PROP_VIDEO_W => self.state.video_width = 0,
                PROP_VIDEO_H => self.state.video_height = 0,
                PROP_VIDEO_FPS => self.state.video_fps = 0.0,
                PROP_VIDEO_PIXFMT => self.state.video_pixfmt.clear(),
                PROP_VIDEO_PRIMARIES => self.state.video_primaries.clear(),
                PROP_HWDEC_CURRENT => self.state.hwdec_current.clear(),
                PROP_CURRENT_EDITION => self.state.current_edition = None,
                _ => {}
            }
            return;
        }

        unsafe {
            match key {
                PROP_PAUSE if prop.format == ffi::MPV_FORMAT_FLAG => {
                    self.state.paused = *(prop.data as *const c_int) != 0;
                }
                PROP_TIME_POS if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                    let v = *(prop.data as *const f64);
                    if v.is_finite() {
                        self.state.time_pos = v.max(0.0);
                    }
                }
                PROP_DURATION if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                    let v = *(prop.data as *const f64);
                    if v.is_finite() {
                        self.state.duration = v.max(0.0);
                    }
                }
                PROP_VOLUME if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                    let v = *(prop.data as *const f64);
                    if v.is_finite() {
                        self.state.volume = v;
                    }
                }
                PROP_MUTE if prop.format == ffi::MPV_FORMAT_FLAG => {
                    self.state.mute = *(prop.data as *const c_int) != 0;
                }
                PROP_SPEED if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                    let v = *(prop.data as *const f64);
                    if v.is_finite() {
                        self.state.speed = v;
                    }
                }
                PROP_EOF if prop.format == ffi::MPV_FORMAT_FLAG => {
                    self.state.eof_reached = *(prop.data as *const c_int) != 0;
                }
                PROP_PAUSED_FOR_CACHE if prop.format == ffi::MPV_FORMAT_FLAG => {
                    self.state.buffering = *(prop.data as *const c_int) != 0;
                }
                PROP_CACHE_BUFFERING if prop.format == ffi::MPV_FORMAT_INT64 => {
                    self.state.cache_percent = Some(*(prop.data as *const i64));
                }
                PROP_DEMUXER_CACHE_DUR if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                    let v = *(prop.data as *const f64);
                    if v.is_finite() {
                        self.state.cache_duration = v.max(0.0);
                    }
                }
                PROP_MEDIA_TITLE if prop.format == ffi::MPV_FORMAT_STRING => {
                    let cstr_ptr = *(prop.data as *const *const c_char);
                    if !cstr_ptr.is_null() {
                        self.state.media_title =
                            CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    }
                }
                PROP_FILENAME if prop.format == ffi::MPV_FORMAT_STRING => {
                    let cstr_ptr = *(prop.data as *const *const c_char);
                    if !cstr_ptr.is_null() {
                        self.state.filename =
                            CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    }
                }
                PROP_VIDEO_W if prop.format == ffi::MPV_FORMAT_INT64 => {
                    self.state.video_width = *(prop.data as *const i64);
                }
                PROP_VIDEO_H if prop.format == ffi::MPV_FORMAT_INT64 => {
                    self.state.video_height = *(prop.data as *const i64);
                }
                PROP_VIDEO_FPS if prop.format == ffi::MPV_FORMAT_DOUBLE => {
                    let v = *(prop.data as *const f64);
                    if v.is_finite() && v > 0.0 {
                        self.state.video_fps = v;
                    }
                }
                PROP_VIDEO_CODEC if prop.format == ffi::MPV_FORMAT_STRING => {
                    let cstr_ptr = *(prop.data as *const *const c_char);
                    if !cstr_ptr.is_null() {
                        self.state.video_codec =
                            CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    }
                }
                PROP_VIDEO_PIXFMT if prop.format == ffi::MPV_FORMAT_STRING => {
                    let cstr_ptr = *(prop.data as *const *const c_char);
                    if !cstr_ptr.is_null() {
                        self.state.video_pixfmt =
                            CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    }
                }
                PROP_VIDEO_PRIMARIES if prop.format == ffi::MPV_FORMAT_STRING => {
                    let cstr_ptr = *(prop.data as *const *const c_char);
                    if !cstr_ptr.is_null() {
                        self.state.video_primaries =
                            CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    }
                }
                PROP_AUDIO_CODEC if prop.format == ffi::MPV_FORMAT_STRING => {
                    let cstr_ptr = *(prop.data as *const *const c_char);
                    if !cstr_ptr.is_null() {
                        self.state.audio_codec =
                            CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    }
                }
                PROP_HWDEC_CURRENT if prop.format == ffi::MPV_FORMAT_STRING => {
                    let cstr_ptr = *(prop.data as *const *const c_char);
                    if !cstr_ptr.is_null() {
                        self.state.hwdec_current =
                            CStr::from_ptr(cstr_ptr).to_string_lossy().into_owned();
                    }
                }
                PROP_TRACK_LIST => {
                    *should_refresh_tracks = true;
                }
                PROP_EDITION_COUNT => {
                    *should_refresh_editions = true;
                }
                PROP_CURRENT_EDITION if prop.format == ffi::MPV_FORMAT_INT64 => {
                    let id = *(prop.data as *const i64);
                    self.state.current_edition = if id >= 0 { Some(id) } else { None };
                    *should_refresh_tracks = true;
                }
                PROP_PLAYLIST_COUNT | PROP_PLAYLIST_POS => {
                    *should_refresh_playlist = true;
                }
                _ => {}
            }
        }
    }

    fn summarize_stream_error(&self, error_code: c_int) -> String {
        for line in self.recent_logs.iter().rev() {
            let low = line.to_ascii_lowercase();
            if low.contains("403 forbidden") || low.contains("http error 403") {
                return "HTTP 403 Forbidden — channel may be geo-blocked (try switching VPN location) or restricted".to_string();
            }
            if low.contains("451 ") {
                return "HTTP 451 Unavailable — geo-blocked in current region (try switching VPN location)".to_string();
            }
            if low.contains("404 not found") || low.contains("http error 404") {
                return "HTTP 404 Not Found — channel stream is currently offline or expired".to_string();
            }
            if low.contains("401 unauthorized") || low.contains("http error 401") {
                return "HTTP 401 Unauthorized — stream token expired or login required".to_string();
            }
            if low.contains("http error 5") || low.contains("502 bad gateway") || low.contains("503 service") || low.contains("504 gateway") {
                return "Remote stream server error (5xx) — channel temporarily offline".to_string();
            }
            if low.contains("timed out") || low.contains("timeout") {
                return "Connection timed out — stream server unreachable or slow".to_string();
            }
            if low.contains("connection refused") {
                return "Connection refused — channel server is offline".to_string();
            }
            if low.contains("failed to resolve") || low.contains("name or service not known") || low.contains("nodename nor servname") {
                return "DNS lookup failed — server domain unreachable".to_string();
            }
            if low.contains("ssl") || low.contains("tls") || low.contains("certificate") {
                return format!("TLS/SSL error: {line}");
            }
        }
        if let Some(last) = self.recent_logs.iter().rev().find(|l| {
            let low = l.to_ascii_lowercase();
            !low.contains("failed to recognize file format") && !low.is_empty()
        }) {
            return last.clone();
        }
        if error_code < 0 {
            ffi::error_string(error_code)
        } else {
            "Channel stream failed to open (may be offline or not 24/7)".to_string()
        }
    }

    pub fn destroy(&mut self) {
        if !self.destroyed && !self.handle.is_null() {
            unsafe {
                ffi::mpv_terminate_destroy(self.handle);
            }
            self.handle = ptr::null_mut();
            self.destroyed = true;
        }
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        self.destroy();
    }
}
