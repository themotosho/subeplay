use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::mpv::NetworkOptions;
use crate::playlist::MediaKind;
use crate::security;
use crate::vpn::VpnSettings;

const MAX_FAILED_CHANNELS: usize = 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentStream {
    pub url: String,
    pub title: String,
    pub kind: MediaKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedState {
    pub volume: f64,
    pub network: NetworkOptions,
    pub recent_streams: Vec<RecentStream>,
    #[serde(default)]
    pub vpn: VpnSettings,
    #[serde(default)]
    pub favorite_channels: Vec<String>,
    #[serde(default)]
    pub failed_channels: BTreeMap<String, String>,
}

impl Default for SavedState {
    fn default() -> Self {
        Self {
            volume: 100.0,
            network: NetworkOptions::default(),
            recent_streams: Vec::new(),
            vpn: VpnSettings::default(),
            favorite_channels: Vec::new(),
            failed_channels: BTreeMap::new(),
        }
    }
}

impl SavedState {
    /// Resolve the active `state.json` path:
    /// 1. Explicit `--portable` flag or `SUBEPLAY_PORTABLE=1`: `<portable_root>/portable_data/state.json`
    /// 2. Auto-portable: if `portable_data/` or `subeplay-state.json` exists next to the executable
    ///    (or next to `SubePlay.app` on macOS), store settings right beside the app!
    /// 3. Standard OS config directory (`~/Library/Application Support`, `%APPDATA%`, `~/.config`).
    fn portable_root() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let exe_dir = exe.parent()?;
        // Inside a macOS `.app` bundle (`Foo.app/Contents/MacOS/subeplay`),
        // look right next to the `.app` bundle first so portable USB / folder installs work cleanly.
        if exe_dir.file_name().and_then(|n| n.to_str()) == Some("MacOS") {
            if let Some(contents) = exe_dir.parent() {
                if contents.file_name().and_then(|n| n.to_str()) == Some("Contents") {
                    if let Some(bundle) = contents.parent() {
                        if let Some(bundle_parent) = bundle.parent() {
                            return Some(bundle_parent.to_path_buf());
                        }
                    }
                }
            }
        }
        Some(exe_dir.to_path_buf())
    }

    fn portable_config_path() -> Option<PathBuf> {
        let root = Self::portable_root()?;
        let explicit_portable = std::env::args().any(|a| a == "--portable")
            || std::env::var("SUBEPLAY_PORTABLE")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);

        let adjacent_file = root.join("subeplay-state.json");
        if adjacent_file.is_file() {
            return Some(adjacent_file);
        }

        let portable_dir = root.join("portable_data");
        if explicit_portable || portable_dir.is_dir() {
            return Some(portable_dir.join("state.json"));
        }

        None
    }

    fn config_path() -> Option<PathBuf> {
        if let Some(portable) = Self::portable_config_path() {
            return Some(portable);
        }
        ProjectDirs::from("com", "subetech", "SubePlay")
            .map(|dirs| dirs.config_dir().join("state.json"))
    }

    fn legacy_config_paths() -> Vec<PathBuf> {
        let mut paths = Vec::new();
        if let Some(dirs) = ProjectDirs::from("dev", "aeonflux", "AeonFluxPlayer") {
            paths.push(dirs.config_dir().join("state.json"));
        }
        if let Some(dirs) = ProjectDirs::from("dev", "fluxplayer", "FluxPlayer") {
            paths.push(dirs.config_dir().join("state.json"));
        }
        paths
    }

    pub fn load() -> Self {
        if let Some(path) = Self::config_path() {
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(state) = serde_json::from_str(&text) {
                    return state;
                }
            }
        }
        // Seamless one-time migration from previous AeonFluxPlayer / FluxPlayer config if present.
        for legacy in Self::legacy_config_paths() {
            if let Ok(text) = fs::read_to_string(&legacy) {
                if let Ok(state) = serde_json::from_str::<Self>(&text) {
                    state.save();
                    return state;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        let _ = write_private_json_atomic(&path, self);
    }

    pub fn record_stream(&mut self, url: &str, title: &str) {
        let url = url.trim().to_string();
        if url.is_empty() {
            return;
        }
        let kind = MediaKind::detect(&url);
        if !kind.is_network() {
            return;
        }
        self.recent_streams.retain(|r| r.url != url);
        self.recent_streams.insert(
            0,
            RecentStream {
                url,
                title: title.to_string(),
                kind,
            },
        );
        self.recent_streams.truncate(15);
        self.save();
    }

    pub fn is_favorite_channel(&self, url: &str) -> bool {
        self.favorite_channels.iter().any(|u| u == url)
    }

    pub fn toggle_favorite_channel(&mut self, url: &str) -> bool {
        if let Some(pos) = self.favorite_channels.iter().position(|u| u == url) {
            self.favorite_channels.remove(pos);
            self.save();
            false
        } else {
            self.favorite_channels.push(url.to_string());
            self.save();
            true
        }
    }

    pub fn mark_channel_failed(&mut self, url: &str, reason: &str) {
        let key = url.trim().to_string();
        if key.is_empty() {
            return;
        }
        let short = compact_failure_reason(reason);
        self.failed_channels.insert(key, short);
        while self.failed_channels.len() > MAX_FAILED_CHANNELS {
            if let Some(first_key) = self.failed_channels.keys().next().cloned() {
                self.failed_channels.remove(&first_key);
            } else {
                break;
            }
        }
        self.save();
    }

    pub fn clear_channel_failed(&mut self, url: &str) {
        if self.failed_channels.remove(url.trim()).is_some() {
            self.save();
        }
    }
}

fn compact_failure_reason(reason: &str) -> String {
    let low = reason.to_ascii_lowercase();
    if low.contains("403") {
        "HTTP 403 (geo-blocked / restricted)".to_string()
    } else if low.contains("451") {
        "HTTP 451 (geo-blocked)".to_string()
    } else if low.contains("404") {
        "HTTP 404 (offline)".to_string()
    } else if low.contains("401") {
        "HTTP 401 (unauthorized)".to_string()
    } else if low.contains("5xx") || low.contains("502") || low.contains("503") || low.contains("504")
    {
        "Server error (offline)".to_string()
    } else if low.contains("timed out") || low.contains("timeout") {
        "Connection timed out".to_string()
    } else if low.contains("connection refused") {
        "Connection refused".to_string()
    } else if low.contains("dns") {
        "DNS lookup failed".to_string()
    } else if low.contains("tls") || low.contains("ssl") {
        "TLS/SSL error".to_string()
    } else {
        let trimmed = reason.trim();
        if trimmed.is_empty() {
            "Failed to connect".to_string()
        } else {
            security::truncate_chars(trimmed, 64)
        }
    }
}

/// Atomically serialize `state` to `path` with owner-only permissions (`0600` on Unix)
/// so stored WireGuard private keys and proxy passwords are protected from other local users
/// and never half-written on crash.
fn write_private_json_atomic(path: &Path, state: &SavedState) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }
    let json = serde_json::to_string_pretty(state).map_err(std::io::Error::other)?;
    let suffix = security::random_u64();
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("state.json");
    let tmp_path = path.with_file_name(format!(".{file_name}.{suffix:016x}.tmp"));

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts.open(&tmp_path)?;
    if let Err(err) = file.write_all(json.as_bytes()).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpn::VpnProfile;

    #[test]
    fn deserializes_legacy_state_without_vpn_field() {
        let legacy_json = r#"{
            "volume": 85.0,
            "network": {
                "cache_secs": 30.0,
                "rtsp_transport": "Tcp",
                "user_agent": "",
                "ytdl_enabled": true
            },
            "recent_streams": []
        }"#;
        let state: SavedState =
            serde_json::from_str(legacy_json).expect("legacy state.json should deserialize");
        assert_eq!(state.volume, 85.0);
        assert!(state.vpn.profiles.is_empty());
        assert!(!state.vpn.kill_switch);
        assert!(state.vpn.last_profile_id.is_none());
    }

    #[test]
    fn round_trips_vpn_settings_in_saved_state() {
        let mut state = SavedState::default();
        let profile = VpnProfile::new_socks5(
            "Home SOCKS".to_string(),
            "127.0.0.1".to_string(),
            1080,
            "user".to_string(),
            "secret".to_string(),
        );
        state.vpn.last_profile_id = Some(profile.id.clone());
        state.vpn.kill_switch = true;
        state.vpn.profiles.push(profile);

        let json = serde_json::to_string(&state).expect("serialize SavedState");
        let parsed: SavedState = serde_json::from_str(&json).expect("deserialize SavedState");
        assert!(parsed.vpn.kill_switch);
        assert_eq!(parsed.vpn.profiles.len(), 1);
        assert_eq!(parsed.vpn.profiles[0].name, "Home SOCKS");
        assert_eq!(parsed.vpn.profiles[0].endpoint_summary(), "127.0.0.1:1080");
    }

    #[test]
    fn compacts_multibyte_utf8_failure_reasons_without_panicking() {
        // > 64 Unicode chars and > 180 UTF-8 bytes; old `&trimmed[..64]` panicked mid-char!
        let long_jp = "テレビ東京ライブ — 接続に失敗しました：ストリームが現在オフラインか地域制限されています。別のチャンネルまたは別のVPNリージョンをお試しください。";
        let short = compact_failure_reason(long_jp);
        assert!(short.ends_with('…'));
        assert_eq!(short.chars().count(), 65);
    }

    #[test]
    fn atomic_save_creates_owner_only_file() {
        let dir = std::env::temp_dir().join(format!("subeplay-state-test-{:x}", security::random_u64()));
        let path = dir.join("state.json");
        let state = SavedState::default();
        write_private_json_atomic(&path, &state).expect("atomic save should succeed");
        let raw = fs::read_to_string(&path).expect("saved state readable");
        let parsed: SavedState = serde_json::from_str(&raw).expect("valid JSON");
        assert_eq!(parsed.volume, 100.0);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
