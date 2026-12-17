use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::channels::FeedChannel;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    LocalFile,
    Hls,
    Rtsp,
    Rtmp,
    Http,
    Stream,
    ChannelFeed,
}

impl MediaKind {
    pub fn detect(uri: &str) -> Self {
        let lower = uri.trim().to_ascii_lowercase();
        if lower.starts_with("rtsp://") || lower.starts_with("rtsps://") {
            Self::Rtsp
        } else if lower.starts_with("rtmp://") || lower.starts_with("rtmps://") {
            Self::Rtmp
        } else if lower.starts_with("http://") || lower.starts_with("https://") {
            if lower.contains(".m3u8") || lower.contains("format=m3u8") {
                Self::Hls
            } else {
                Self::Http
            }
        } else if lower.contains("://") {
            Self::Stream
        } else {
            Self::LocalFile
        }
    }

    pub fn is_network(self) -> bool {
        !matches!(self, Self::LocalFile)
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::LocalFile => "FILE",
            Self::Hls => "HLS",
            Self::Rtsp => "RTSP",
            Self::Rtmp => "RTMP",
            Self::Http => "HTTP",
            Self::Stream => "NET",
            Self::ChannelFeed => "FEED",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaItem {
    pub uri: String,
    pub title: String,
    pub kind: MediaKind,
    /// Parsed channels for multi-channel network feeds (M3U / M3U8 IPTV / PLS).
    #[serde(default)]
    pub channels: Vec<FeedChannel>,
    #[serde(default)]
    pub active_channel: Option<usize>,
}

impl MediaItem {
    pub fn from_uri(uri: impl Into<String>, custom_title: Option<String>) -> Self {
        let uri = uri.into().trim().to_string();
        let kind = MediaKind::detect(&uri);
        let title = match custom_title {
            Some(t) if !t.trim().is_empty() => t.trim().to_string(),
            _ => infer_title(&uri, kind),
        };
        Self {
            uri,
            title,
            kind,
            channels: Vec::new(),
            active_channel: None,
        }
    }

    pub fn from_path(path: &Path) -> Self {
        let uri = path.to_string_lossy().into_owned();
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| uri.clone());
        Self {
            uri,
            title,
            kind: MediaKind::LocalFile,
            channels: Vec::new(),
            active_channel: None,
        }
    }

    pub fn set_channels(&mut self, channels: Vec<FeedChannel>) {
        if !channels.is_empty() {
            self.kind = MediaKind::ChannelFeed;
            self.channels = channels;
            self.active_channel = Some(0);
        }
    }

    pub fn active_playback_uri(&self) -> &str {
        if let Some(ch_idx) = self.active_channel {
            if let Some(ch) = self.channels.get(ch_idx) {
                return &ch.url;
            }
        }
        &self.uri
    }

    pub fn active_display_title(&self) -> String {
        if let Some(ch_idx) = self.active_channel {
            if let Some(ch) = self.channels.get(ch_idx) {
                return format!("{} — {}", ch.name, self.title);
            }
        }
        self.title.clone()
    }
}

fn infer_title(uri: &str, kind: MediaKind) -> String {
    if !kind.is_network() {
        return Path::new(uri)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| uri.to_string());
    }

    let without_query = uri.split('?').next().unwrap_or(uri);
    if let Some(last) = without_query.rsplit('/').find(|seg| !seg.is_empty()) {
        if !last.contains(':') && last.len() >= 3 {
            return last.to_string();
        }
    }
    uri.to_string()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LoopMode {
    #[default]
    Off,
    RepeatAll,
    RepeatOne,
}

impl LoopMode {
    pub fn cycle(self) -> Self {
        match self {
            Self::Off => Self::RepeatAll,
            Self::RepeatAll => Self::RepeatOne,
            Self::RepeatOne => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Loop: Off",
            Self::RepeatAll => "Loop: All",
            Self::RepeatOne => "Loop: One",
        }
    }
}

#[derive(Debug, Default)]
pub struct Playlist {
    pub items: Vec<MediaItem>,
    pub current: Option<usize>,
    pub loop_mode: LoopMode,
    pub shuffle: bool,
    shuffle_seed: u64,
}

impl Playlist {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            current: None,
            loop_mode: LoopMode::Off,
            shuffle: false,
            shuffle_seed: 0x5EED_CAFE_1234_5678,
        }
    }

    pub fn push(&mut self, item: MediaItem) -> usize {
        self.items.push(item);
        self.items.len() - 1
    }

    pub fn current_item(&self) -> Option<&MediaItem> {
        self.current.and_then(|idx| self.items.get(idx))
    }


    pub fn remove(&mut self, idx: usize) {
        if idx >= self.items.len() {
            return;
        }
        self.items.remove(idx);
        if let Some(cur) = self.current {
            if self.items.is_empty() {
                self.current = None;
            } else if idx < cur {
                self.current = Some(cur - 1);
            } else if idx == cur {
                self.current = Some(cur.min(self.items.len() - 1));
            }
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.current = None;
    }

    pub fn next_index(&mut self, auto_advance: bool) -> Option<usize> {
        let len = self.items.len();
        if len == 0 {
            return None;
        }

        if auto_advance && self.loop_mode == LoopMode::RepeatOne {
            return self.current.or(Some(0));
        }

        if self.shuffle && len > 1 {
            self.shuffle_seed = self
                .shuffle_seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let mut pick = ((self.shuffle_seed >> 33) as usize) % len;
            if Some(pick) == self.current {
                pick = (pick + 1) % len;
            }
            return Some(pick);
        }

        match self.current {
            None => Some(0),
            Some(cur) if cur + 1 < len => Some(cur + 1),
            Some(_) => {
                if self.loop_mode == LoopMode::RepeatAll || !auto_advance {
                    Some(0)
                } else {
                    None
                }
            }
        }
    }

    pub fn prev_index(&self) -> Option<usize> {
        let len = self.items.len();
        if len == 0 {
            return None;
        }
        match self.current {
            None => Some(0),
            Some(0) => Some(len - 1),
            Some(cur) => Some(cur - 1),
        }
    }
}

pub struct SampleStream {
    pub name: &'static str,
    pub tag: &'static str,
    pub url: &'static str,
}

pub const DEFAULT_STREAM_TITLE: &str = "Japan Live TV";
pub const DEFAULT_STREAM_URL: &str = "https://iptv-org.github.io/iptv/countries/jp.m3u";

pub const FAMELACK_JP_TITLE: &str = "Famelack Japan Live TV";
pub const FAMELACK_JP_URL: &str =
    "https://raw.githubusercontent.com/famelack/famelack-data/main/tv/countries/jp.json";

pub const GLOBAL_STREAM_TITLE: &str = "Global Live TV (All Countries)";
pub const GLOBAL_STREAM_URL: &str = "https://iptv-org.github.io/iptv/index.m3u";

pub const FAMELACK_GLOBAL_TITLE: &str = "Famelack Global TV (All Countries)";
pub const FAMELACK_GLOBAL_URL: &str =
    "https://raw.githubusercontent.com/famelack/famelack-data/main/tv/categories/all.json";

pub const SAMPLE_STREAMS: &[SampleStream] = &[
    SampleStream {
        name: "Japan Live TV (Default)",
        tag: "IPTV",
        url: DEFAULT_STREAM_URL,
    },
    SampleStream {
        name: "Famelack Japan Live TV (33 Live)",
        tag: "TV",
        url: FAMELACK_JP_URL,
    },
    SampleStream {
        name: "Global Live TV (All Countries)",
        tag: "IPTV",
        url: GLOBAL_STREAM_URL,
    },
    SampleStream {
        name: "Famelack Global TV (7,300+ Live)",
        tag: "TV",
        url: FAMELACK_GLOBAL_URL,
    },
    SampleStream {
        name: "Big Buck Bunny (5 Streams / Qualities)",
        tag: "HLS",
        url: "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8",
    },
    SampleStream {
        name: "Tears of Steel (Multi-Variant)",
        tag: "HLS",
        url: "https://demo.unified-streaming.com/k8s/features/stable/video/tears-of-steel/tears-of-steel.ism/.m3u8",
    },
    SampleStream {
        name: "Apple BipBop fMP4 (Multi-Audio & Subs)",
        tag: "HLS",
        url: "https://devstreaming-cdn.apple.com/videos/streaming/examples/img_bipbop_adv_example_fmp4/master.m3u8",
    },
];

pub fn is_subtitle_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("srt" | "ass" | "ssa" | "vtt" | "sub" | "idx" | "sup" | "smi" | "lrc")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_media_kinds() {
        assert_eq!(
            MediaKind::detect("https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8"),
            MediaKind::Hls
        );
        assert_eq!(
            MediaKind::detect("rtsp://192.168.1.10:554/stream1"),
            MediaKind::Rtsp
        );
        assert_eq!(
            MediaKind::detect("rtmp://live.example.com/app/key"),
            MediaKind::Rtmp
        );
        assert_eq!(
            MediaKind::detect("https://example.com/movie.mp4"),
            MediaKind::Http
        );
        assert_eq!(
            MediaKind::detect("/Users/steven/Movies/demo.mkv"),
            MediaKind::LocalFile
        );
    }

    #[test]
    fn detects_subtitle_extensions() {
        assert!(is_subtitle_file(Path::new("movie.en.srt")));
        assert!(is_subtitle_file(Path::new("anime.ASS")));
        assert!(is_subtitle_file(Path::new("captions.vtt")));
        assert!(!is_subtitle_file(Path::new("video.mkv")));
    }

    #[test]
    fn playlist_navigation_and_looping() {
        let mut pl = Playlist::new();
        pl.push(MediaItem::from_uri("https://a.example/1.m3u8", None));
        pl.push(MediaItem::from_uri("https://a.example/2.m3u8", None));

        pl.current = Some(0);
        assert_eq!(pl.next_index(true), Some(1));

        pl.current = Some(1);
        assert_eq!(pl.next_index(true), None);

        pl.loop_mode = LoopMode::RepeatAll;
        assert_eq!(pl.next_index(true), Some(0));

        pl.loop_mode = LoopMode::RepeatOne;
        assert_eq!(pl.next_index(true), Some(1));

        pl.current = Some(0);
        assert_eq!(pl.prev_index(), Some(1));
    }
}
