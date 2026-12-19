use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Modifiers, Pos2, Rect,
    RichText, Sense, Stroke, Vec2, ViewportCommand,
};

use crate::channels::{
    looks_like_playlist_feed, probe_feed_channels, rewrite_famelack_page_url, FeedChannel,
};
use crate::dash_bridge::{is_dash_mpd_url, DashToHlsBridge};
use crate::mpv::{
    AspectOverride, DeinterlaceMode, GlVideoRenderer, HwdecMode, MpvPlayer, PlayerEvent,
    RtspTransport, StreamHeaders,
};
use crate::playlist::{
    is_subtitle_file, LoopMode, MediaItem, MediaKind, Playlist, DEFAULT_STREAM_TITLE,
    DEFAULT_STREAM_URL, FAMELACK_GLOBAL_TITLE, FAMELACK_GLOBAL_URL, FAMELACK_JP_TITLE,
    FAMELACK_JP_URL, GLOBAL_STREAM_TITLE, GLOBAL_STREAM_URL, SAMPLE_STREAMS,
};
use crate::security;
use crate::state::SavedState;
use crate::vpn::{
    expressvpn, format_bytes, VpnBackend, VpnManager, VpnProfile, VpnRegion, VpnStateUpdate,
    VpnStatus, WireGuardConfig, EXPRESS_PROTOCOLS,
};
use crate::youtube::{self, ResolvedYouTubeStream, YouTubeSearchResult};

// Apple-inspired Liquid Glass & macOS Dark Vibrancy palette
const BG_CANVAS: Color32 = Color32::from_rgb(7, 8, 13);
const BG_PANEL: Color32 = Color32::from_rgba_premultiplied(16, 19, 27, 232);
const BG_GLASS_DOCK: Color32 = Color32::from_rgba_premultiplied(21, 23, 35, 238);
const BG_ELEVATED: Color32 = Color32::from_rgba_premultiplied(16, 16, 16, 16);
const BG_HOVER: Color32 = Color32::from_rgba_premultiplied(28, 28, 28, 28);
const BORDER_SUBTLE: Color32 = Color32::from_rgba_premultiplied(26, 26, 26, 26);
const BORDER_SPECULAR: Color32 = Color32::from_rgba_premultiplied(48, 48, 48, 48);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(245, 247, 252);
const TEXT_MUTED: Color32 = Color32::from_rgb(154, 162, 178);
const ACCENT: Color32 = Color32::from_rgb(10, 132, 255); // Apple Dark System Blue
const ACCENT_HOVER: Color32 = Color32::from_rgb(64, 156, 255);
const ACCENT_GLASS: Color32 = Color32::from_rgba_premultiplied(2, 24, 46, 46);
const LIVE_RED: Color32 = Color32::from_rgb(255, 69, 58); // Apple System Red
const FEED_CYAN: Color32 = Color32::from_rgb(100, 210, 255); // Apple System Cyan
const BUFFER_COLOR: Color32 = Color32::from_rgba_premultiplied(32, 68, 82, 82);
const VPN_GREEN: Color32 = Color32::from_rgb(48, 209, 88); // Apple System Green
const VPN_GREEN_BG: Color32 = Color32::from_rgba_premultiplied(7, 30, 12, 36);
const VPN_RED_BG: Color32 = Color32::from_rgba_premultiplied(38, 10, 9, 38);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VpnModalTab {
    ExpressVpn,
    CustomProfiles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VpnAddTab {
    WireGuard,
    Socks5,
    Http,
}

const SPEED_PRESETS: &[f64] = &[0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0];

struct OsdToast {
    message: String,
    expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchSourceTab {
    All,
    Feeds,
    YouTube,
}

struct YouTubeSearchResponse {
    seq: u64,
    query: String,
    live_only: bool,
    result: Result<Vec<YouTubeSearchResult>, String>,
}

struct FeedSearchHit {
    playlist_idx: usize,
    channel_idx: usize,
    score: u32,
    feed_title: String,
    channel: FeedChannel,
}

struct FeedProbeResult {
    playlist_idx: usize,
    uri: String,
    play_now: bool,
    initial_channel_id: Option<String>,
    channels: Option<Vec<FeedChannel>>,
}

struct YouTubeResolveResult {
    seq: u64,
    source_uri: String,
    display_name: String,
    is_channel_switch: bool,
    result: Result<ResolvedYouTubeStream, String>,
}

pub struct SubePlayApp {
    egui_ctx: egui::Context,
    player: MpvPlayer,
    renderer: Arc<Mutex<GlVideoRenderer>>,
    playlist: Playlist,
    saved: SavedState,

    // Async multi-channel M3U / PLS / Famelack JSON feed probing
    probe_tx: Sender<FeedProbeResult>,
    probe_rx: Receiver<FeedProbeResult>,
    probing_feeds: usize,
    probing_feed_uris: HashSet<String>,
    pending_default_stream_idx: Option<usize>,

    // Async built-in YouTube Live HLS resolution
    yt_tx: Sender<YouTubeResolveResult>,
    yt_rx: Receiver<YouTubeResolveResult>,
    playback_request_seq: u64,
    resolving_youtube: bool,

    // Global Stream Search (cross-feed IPTV/Famelack + public YouTube search)
    yt_search_tx: Sender<YouTubeSearchResponse>,
    yt_search_rx: Receiver<YouTubeSearchResponse>,
    yt_search_seq: u64,
    show_search_modal: bool,
    focus_search_input: bool,
    search_query_input: String,
    search_tab: SearchSourceTab,
    search_yt_live_only: bool,
    search_yt_loading: bool,
    search_yt_results: Vec<YouTubeSearchResult>,
    search_yt_error: Option<String>,
    search_yt_last_query: String,
    search_yt_last_live_only: bool,

    // Built-in VPN (ExpressVPN Country/State/City + WireGuard userspace / SOCKS5 / HTTP proxy)
    vpn: VpnManager,
    dash_bridge: Option<DashToHlsBridge>,
    show_vpn_modal: bool,
    show_vpn_quick_picker: bool,
    vpn_modal_tab: VpnModalTab,
    vpn_selected_country: String,
    vpn_selected_state: String,
    vpn_selected_region_id: String,
    vpn_location_search: String,
    vpn_add_tab: VpnAddTab,
    vpn_name_input: String,
    vpn_country_input: String,
    vpn_state_input: String,
    vpn_city_input: String,
    vpn_wg_text_input: String,
    vpn_host_input: String,
    vpn_port_input: String,
    vpn_user_input: String,
    vpn_pass_input: String,
    vpn_form_error: Option<String>,

    // UI state
    show_playlist: bool,
    show_channels: bool,
    channel_search: String,
    channel_country_filter: Option<String>,
    channel_group_filter: Option<String>,
    channel_favorites_only: bool,
    hide_failed_channels: bool,
    working_channels: HashSet<String>,
    show_stream_modal: bool,
    stream_url_input: String,
    stream_title_input: String,
    focus_stream_input: bool,
    fullscreen: bool,
    last_pointer_move: Instant,
    last_pointer_pos: Option<Pos2>,
    scrubbing_time: Option<f64>,
    osd: Option<OsdToast>,
    startup_error: Option<String>,
    last_window_title: String,
}

impl SubePlayApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        initial_targets: Vec<String>,
    ) -> Result<Self, String> {
        configure_theme(&cc.egui_ctx);

        let saved = SavedState::load();
        let player = MpvPlayer::new(saved.volume, &saved.network)?;
        let renderer = Arc::new(Mutex::new(GlVideoRenderer::new(player.raw_handle())));
        let (probe_tx, probe_rx) = mpsc::channel();
        let (yt_tx, yt_rx) = mpsc::channel();
        let (yt_search_tx, yt_search_rx) = mpsc::channel();

        let vpn = VpnManager::new();
        let default_modal_tab = if vpn.has_expressvpn() {
            VpnModalTab::ExpressVpn
        } else {
            VpnModalTab::CustomProfiles
        };
        let initial_country = saved
            .vpn
            .last_country
            .clone()
            .unwrap_or_else(|| "United States".to_string());
        let initial_state = saved.vpn.last_state.clone().unwrap_or_default();
        let initial_region = saved.vpn.last_region_id.clone().unwrap_or_default();

        let mut app = Self {
            egui_ctx: cc.egui_ctx.clone(),
            player,
            renderer,
            playlist: Playlist::new(),
            saved,
            probe_tx,
            probe_rx,
            probing_feeds: 0,
            probing_feed_uris: HashSet::new(),
            pending_default_stream_idx: None,
            yt_tx,
            yt_rx,
            playback_request_seq: 0,
            resolving_youtube: false,
            yt_search_tx,
            yt_search_rx,
            yt_search_seq: 0,
            show_search_modal: false,
            focus_search_input: false,
            search_query_input: String::new(),
            search_tab: SearchSourceTab::All,
            search_yt_live_only: true,
            search_yt_loading: false,
            search_yt_results: Vec::new(),
            search_yt_error: None,
            search_yt_last_query: String::new(),
            search_yt_last_live_only: true,
            vpn,
            dash_bridge: None,
            show_vpn_modal: false,
            show_vpn_quick_picker: false,
            vpn_modal_tab: default_modal_tab,
            vpn_selected_country: initial_country,
            vpn_selected_state: initial_state,
            vpn_selected_region_id: initial_region,
            vpn_location_search: String::new(),
            vpn_add_tab: VpnAddTab::WireGuard,
            vpn_name_input: String::new(),
            vpn_country_input: String::new(),
            vpn_state_input: String::new(),
            vpn_city_input: String::new(),
            vpn_wg_text_input: String::new(),
            vpn_host_input: String::new(),
            vpn_port_input: "1080".to_string(),
            vpn_user_input: String::new(),
            vpn_pass_input: String::new(),
            vpn_form_error: None,
            show_playlist: false,
            show_channels: false,
            channel_search: String::new(),
            channel_country_filter: None,
            channel_group_filter: None,
            channel_favorites_only: false,
            hide_failed_channels: false,
            working_channels: HashSet::new(),
            show_stream_modal: false,
            stream_url_input: String::new(),
            stream_title_input: String::new(),
            focus_stream_input: false,
            fullscreen: false,
            last_pointer_move: Instant::now(),
            last_pointer_pos: None,
            scrubbing_time: None,
            osd: None,
            startup_error: None,
            last_window_title: "SubePlay".to_string(),
        };

        if app.vpn.has_expressvpn() {
            app.vpn.refresh_expressvpn(cc.egui_ctx.clone());
        }

        if !initial_targets.is_empty() {
            let mut first_idx = None;
            let mut first_initial_channel = None;
            for target in initial_targets {
                let (uri, custom_title, initial_ch) =
                    if let Some(famelack) = rewrite_famelack_page_url(&target) {
                        (
                            famelack.feed_url,
                            Some(famelack.default_title),
                            famelack.initial_channel_id,
                        )
                    } else {
                        (target, None, None)
                    };
                let item = MediaItem::from_uri(uri, custom_title);
                let idx = app.playlist.push(item);
                if first_idx.is_none() {
                    first_idx = Some(idx);
                    first_initial_channel = initial_ch;
                }
            }
            if let Some(idx) = first_idx {
                app.start_or_probe_item_with_target(
                    &cc.egui_ctx,
                    idx,
                    true,
                    first_initial_channel,
                );
            }
        } else {
            // Default to the Japanese live TV feed on startup, and also include Famelack Japan,
            // Global Live TV, and Famelack Global TV as ready 1-click selectable feeds.
            let default_item = MediaItem::from_uri(
                DEFAULT_STREAM_URL,
                Some(DEFAULT_STREAM_TITLE.to_string()),
            );
            let idx = app.playlist.push(default_item);

            let famelack_jp_item = MediaItem::from_uri(
                FAMELACK_JP_URL,
                Some(FAMELACK_JP_TITLE.to_string()),
            );
            app.playlist.push(famelack_jp_item);

            let global_item = MediaItem::from_uri(
                GLOBAL_STREAM_URL,
                Some(GLOBAL_STREAM_TITLE.to_string()),
            );
            app.playlist.push(global_item);

            let famelack_global_item = MediaItem::from_uri(
                FAMELACK_GLOBAL_URL,
                Some(FAMELACK_GLOBAL_TITLE.to_string()),
            );
            app.playlist.push(famelack_global_item);

            if app.saved.vpn.kill_switch {
                // Wait for ExpressVPN / VPN connection before probing when Kill Switch is active.
                app.pending_default_stream_idx = Some(idx);
            } else {
                app.start_or_probe_item(&cc.egui_ctx, idx, true);
            }
        }

        Ok(app)
    }

    fn show_osd(&mut self, msg: impl Into<String>) {
        self.osd = Some(OsdToast {
            message: msg.into(),
            expires_at: Instant::now() + Duration::from_millis(1600),
        });
    }

    fn vpn_blocks_network(&self) -> bool {
        self.saved.vpn.kill_switch && !self.vpn.is_connected()
    }

    fn enforce_vpn_kill_switch(&mut self, uri: &str) -> bool {
        if MediaKind::detect(uri).is_network() && self.vpn_blocks_network() {
            self.show_osd("VPN Kill Switch active — connect VPN first");
            self.show_vpn_modal = true;
            return true;
        }
        false
    }

    fn connect_vpn_profile(&mut self, ctx: &egui::Context, profile: VpnProfile) {
        self.saved.vpn.last_profile_id = Some(profile.id.clone());
        self.saved.save();
        self.show_osd(format!("Connecting VPN: {}…", profile.name));
        self.vpn.connect(profile, ctx.clone());
    }

    fn connect_express_region(&mut self, ctx: &egui::Context, region_id: String) {
        let label = self
            .vpn
            .find_region(&region_id)
            .map(|r| {
                self.vpn_selected_country = r.country.clone();
                self.vpn_selected_state = r.state.clone().unwrap_or_default();
                self.vpn_selected_region_id = r.id.clone();
                r.display_location()
            })
            .unwrap_or_else(|| {
                let parsed = expressvpn::parse_expressvpn_region(&region_id);
                self.vpn_selected_country = parsed.country.clone();
                self.vpn_selected_state = parsed.state.clone().unwrap_or_default();
                self.vpn_selected_region_id = parsed.id.clone();
                parsed.display_location()
            });

        self.saved.vpn.last_country = Some(self.vpn_selected_country.clone());
        self.saved.vpn.last_state = if self.vpn_selected_state.is_empty() {
            None
        } else {
            Some(self.vpn_selected_state.clone())
        };
        self.saved.vpn.last_region_id = Some(region_id.clone());
        self.saved.vpn.record_recent_region(&region_id);
        self.saved.save();

        self.player.set_http_proxy(None);
        self.show_osd(format!("Connecting ExpressVPN: {label}…"));
        self.vpn.connect_express_region(region_id, ctx.clone());
    }

    fn stop_playback(&mut self) {
        self.playback_request_seq = self.playback_request_seq.wrapping_add(1);
        self.resolving_youtube = false;
        if let Some(bridge) = self.dash_bridge.take() {
            bridge.shutdown();
        }
        self.player.stop();
    }

    fn stop_if_kill_switch_active(&mut self, msg: &str) -> bool {
        let playing_network = self.playlist.current_item().is_some_and(|it| {
            it.kind.is_network() || MediaKind::detect(it.active_playback_uri()).is_network()
        });
        let playback_active = self.player.state.is_loaded
            || self.player.state.is_loading
            || self.dash_bridge.is_some()
            || self.resolving_youtube;
        if self.saved.vpn.kill_switch && !self.vpn.is_connected() && playing_network && playback_active {
            self.stop_playback();
            self.show_osd(msg);
            true
        } else {
            false
        }
    }

    fn disconnect_vpn(&mut self, ctx: &egui::Context) {
        self.vpn.disconnect_active(ctx.clone());
        self.player.set_http_proxy(None);
        if !self.stop_if_kill_switch_active("VPN disconnecting — Kill Switch stopped stream") {
            if matches!(self.vpn.status, VpnStatus::Disconnecting { .. }) {
                self.show_osd("Disconnecting ExpressVPN…");
            } else {
                self.show_osd("VPN disconnected");
            }
        }
    }

    /// Keep cascading Country -> State/Province -> City selections synchronized with available regions.
    fn sync_vpn_location_selection(&mut self) -> (Vec<String>, Vec<String>, Vec<VpnRegion>) {
        if self.vpn.express_regions.is_empty() {
            return (Vec::new(), Vec::new(), Vec::new());
        }

        // Preserve sorted region order (Smart Location, United States, then alphabetical countries).
        let mut countries: Vec<String> = Vec::new();
        for r in &self.vpn.express_regions {
            if !countries.contains(&r.country) {
                countries.push(r.country.clone());
            }
        }
        if !countries.contains(&self.vpn_selected_country) {
            if countries.iter().any(|c| c == "United States") {
                self.vpn_selected_country = "United States".to_string();
            } else if let Some(first) = countries.first() {
                self.vpn_selected_country = first.clone();
            }
        }

        let mut states: Vec<String> = Vec::new();
        for r in &self.vpn.express_regions {
            if r.country == self.vpn_selected_country {
                if let Some(st) = &r.state {
                    if !st.is_empty() && !states.contains(st) {
                        states.push(st.clone());
                    }
                }
            }
        }

        if states.is_empty()
            || (!self.vpn_selected_state.is_empty() && !states.contains(&self.vpn_selected_state))
        {
            self.vpn_selected_state.clear();
        }

        let cities: Vec<VpnRegion> = self
            .vpn
            .express_regions
            .iter()
            .filter(|r| {
                r.country == self.vpn_selected_country
                    && (self.vpn_selected_state.is_empty()
                        || r.state.as_deref() == Some(self.vpn_selected_state.as_str()))
            })
            .cloned()
            .collect();

        if !cities.iter().any(|r| r.id == self.vpn_selected_region_id) {
            if let Some(first) = cities.first() {
                self.vpn_selected_region_id = first.id.clone();
            }
        }

        (countries, states, cities)
    }

    fn country_flag_for(&self, country: &str) -> String {
        self.vpn
            .express_regions
            .iter()
            .find(|r| r.country == country)
            .map(|r| r.flag())
            .unwrap_or_else(|| "🌍".to_string())
    }

    /// Reusable cascading Country -> State/Province -> City selector with Connect + Favorite star.
    /// Returns `Some(region_id)` if the user clicks Connect.
    fn render_cascading_location_picker(
        &mut self,
        ui: &mut egui::Ui,
        id_prefix: &str,
        compact: bool,
    ) -> Option<String> {
        let (countries, _, _) = self.sync_vpn_location_selection();
        if countries.is_empty() {
            if self.vpn.express_loading {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new("Loading ExpressVPN countries, states & cities…")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                });
            } else if let Some(err) = &self.vpn.express_catalog_error {
                ui.label(RichText::new(err).size(11.5).color(LIVE_RED));
            }
            return None;
        }

        let mut connect_region_id: Option<String> = None;
        let combo_w = if compact { 210.0 } else { 245.0 };

        // 1. Country selector
        let mut country_changed = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Country:").size(12.0).color(TEXT_MUTED));
            let selected_flag = self.country_flag_for(&self.vpn_selected_country);
            let country_count = self
                .vpn
                .express_regions
                .iter()
                .filter(|r| r.country == self.vpn_selected_country)
                .count();
            let selected_label = if country_count > 1 {
                format!("{selected_flag} {} ({country_count})", self.vpn_selected_country)
            } else {
                format!("{selected_flag} {}", self.vpn_selected_country)
            };

            egui::ComboBox::from_id_salt(format!("{id_prefix}_country"))
                .width(combo_w)
                .selected_text(selected_label)
                .show_ui(ui, |ui| {
                    for country in &countries {
                        let flag = self.country_flag_for(country);
                        let count = self
                            .vpn
                            .express_regions
                            .iter()
                            .filter(|r| &r.country == country)
                            .count();
                        let lbl = if count > 1 {
                            format!("{flag} {country} ({count})")
                        } else {
                            format!("{flag} {country}")
                        };
                        if ui
                            .selectable_value(
                                &mut self.vpn_selected_country,
                                country.clone(),
                                lbl,
                            )
                            .changed()
                        {
                            country_changed = true;
                        }
                    }
                });
        });

        if country_changed {
            self.vpn_selected_state.clear();
            self.vpn_selected_region_id.clear();
            self.saved.vpn.last_country = Some(self.vpn_selected_country.clone());
            self.saved.vpn.last_state = None;
            self.saved.save();
        }

        let (_, states, _) = self.sync_vpn_location_selection();

        // 2. State / Province selector (shown for countries with states/provinces/regions)
        let mut state_changed = false;
        if !states.is_empty() {
            ui.add_space(4.0);
            let region_word = match self.vpn_selected_country.as_str() {
                "United States" | "Australia" => "State:",
                "Canada" => "Province:",
                _ => "Region:",
            };
            let all_label = match self.vpn_selected_country.as_str() {
                "United States" | "Australia" => format!("All States ({})", states.len()),
                "Canada" => format!("All Provinces ({})", states.len()),
                _ => format!("All Regions ({})", states.len()),
            };
            let selected_state_text = if self.vpn_selected_state.is_empty() {
                all_label.clone()
            } else {
                self.vpn_selected_state.clone()
            };

            ui.horizontal(|ui| {
                ui.label(RichText::new(region_word).size(12.0).color(TEXT_MUTED));
                egui::ComboBox::from_id_salt(format!("{id_prefix}_state"))
                    .width(combo_w)
                    .selected_text(selected_state_text)
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(
                                &mut self.vpn_selected_state,
                                String::new(),
                                all_label,
                            )
                            .changed()
                        {
                            state_changed = true;
                        }
                        for st in &states {
                            let count = self
                                .vpn
                                .express_regions
                                .iter()
                                .filter(|r| {
                                    r.country == self.vpn_selected_country
                                        && r.state.as_deref() == Some(st.as_str())
                                })
                                .count();
                            let lbl = if count > 1 {
                                format!("{st} ({count})")
                            } else {
                                st.clone()
                            };
                            if ui
                                .selectable_value(&mut self.vpn_selected_state, st.clone(), lbl)
                                .changed()
                            {
                                state_changed = true;
                            }
                        }
                    });
            });

            if state_changed {
                self.vpn_selected_region_id.clear();
                self.saved.vpn.last_state = if self.vpn_selected_state.is_empty() {
                    None
                } else {
                    Some(self.vpn_selected_state.clone())
                };
                self.saved.save();
            }
        }

        let (_, _, cities) = self.sync_vpn_location_selection();

        // 3. City / Server selector + Connect + Favorite star
        ui.add_space(4.0);
        let selected_city_label = cities
            .iter()
            .find(|r| r.id == self.vpn_selected_region_id)
            .map(|r| {
                if r.id == "smart" {
                    if let Some(target) = &self.vpn.express_smart_target {
                        let parsed = expressvpn::parse_expressvpn_region(target);
                        format!("Auto (Fastest — {})", parsed.compact_label())
                    } else {
                        "Auto (Fastest)".to_string()
                    }
                } else if self.vpn_selected_state.is_empty() {
                    match &r.state {
                        Some(st) if !r.city.eq_ignore_ascii_case(st) && !r.city.starts_with(st) => {
                            format!("{}, {st}", r.city)
                        }
                        _ => r.city.clone(),
                    }
                } else {
                    r.city.clone()
                }
            })
            .unwrap_or_else(|| "Select city…".to_string());

        ui.horizontal(|ui| {
            ui.label(RichText::new("City:").size(12.0).color(TEXT_MUTED));
            egui::ComboBox::from_id_salt(format!("{id_prefix}_city"))
                .width(combo_w)
                .selected_text(selected_city_label)
                .show_ui(ui, |ui| {
                    for region in &cities {
                        let lbl = if region.id == "smart" {
                            "Auto (Fastest)".to_string()
                        } else if self.vpn_selected_state.is_empty() {
                            match &region.state {
                                Some(st)
                                    if !region.city.eq_ignore_ascii_case(st)
                                        && !region.city.starts_with(st) =>
                                {
                                    format!("{}, {st}", region.city)
                                }
                                _ => region.city.clone(),
                            }
                        } else {
                            region.city.clone()
                        };
                        if ui
                            .selectable_value(
                                &mut self.vpn_selected_region_id,
                                region.id.clone(),
                                lbl,
                            )
                            .changed()
                        {
                            self.saved.vpn.last_region_id =
                                Some(self.vpn_selected_region_id.clone());
                            self.saved.save();
                        }
                    }
                });

            let region_id = self.vpn_selected_region_id.clone();
            if !region_id.is_empty() {
                let is_fav = self.saved.vpn.is_favorite_region(&region_id);
                let star_color = if is_fav { ACCENT } else { TEXT_MUTED };
                if ui
                    .button(RichText::new(if is_fav { "★" } else { "☆" }).color(star_color))
                    .on_hover_text(if is_fav {
                        "Remove from favorites"
                    } else {
                        "Pin to favorite locations"
                    })
                    .clicked()
                {
                    self.saved.vpn.toggle_favorite_region(&region_id);
                    self.saved.save();
                }

                let is_this_connected =
                    self.vpn.active_express_region_id() == Some(region_id.as_str())
                        && self.vpn.is_connected();
                let btn_label = if is_this_connected {
                    "Reconnect"
                } else {
                    "Connect"
                };
                if styled_button(ui, btn_label, !is_this_connected).clicked() {
                    connect_region_id = Some(region_id);
                }
            }
        });

        connect_region_id
    }

    fn import_wireguard_conf_dialog(&mut self) {
        let file = rfd::FileDialog::new()
            .set_title("Import WireGuard Configuration (.conf)")
            .add_filter("WireGuard Config", &["conf", "txt"])
            .pick_file();
        let Some(path) = file else {
            return;
        };
        const MAX_WG_CONF_BYTES: u64 = 256 * 1024;
        let read_res = std::fs::File::open(&path).and_then(|mut f| {
            let mut buf = Vec::new();
            f.by_ref().take(MAX_WG_CONF_BYTES + 1).read_to_end(&mut buf)?;
            if buf.len() as u64 > MAX_WG_CONF_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "File is too large for a WireGuard config (max 256 KB)",
                ));
            }
            String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
        });
        match read_res {
            Ok(text) => {
                self.vpn_wg_text_input = text;
                if self.vpn_name_input.trim().is_empty() {
                    if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                        self.vpn_name_input = stem.to_string();
                    }
                }
                self.vpn_form_error = None;
            }
            Err(e) => {
                self.vpn_form_error = Some(format!("Could not read file: {e}"));
            }
        }
    }

    /// Total selectable channels/programs/streams on the currently active item.
    fn active_channel_count(&self) -> usize {
        let feed_ch = self
            .playlist
            .current_item()
            .map(|it| it.channels.len())
            .unwrap_or(0);
        if feed_ch > 0 {
            return feed_ch;
        }
        if self.player.state.editions.len() > 1 {
            return self.player.state.editions.len();
        }
        if self.player.state.mpv_playlist.len() > 1 {
            return self.player.state.mpv_playlist.len();
        }
        let vids = self.player.state.video_tracks().len();
        if vids > 1 {
            return vids;
        }
        self.player.state.editions.len().max(vids)
    }

    fn open_file_dialog(&mut self, ctx: &egui::Context) {
        let files = rfd::FileDialog::new()
            .set_title("Open Media or Channel Playlist Files")
            .add_filter(
                "Media & Playlists",
                &[
                    "mp4", "mkv", "mov", "avi", "webm", "m4v", "ts", "m2ts", "flv", "wmv", "ogv",
                    "mp3", "flac", "wav", "aac", "ogg", "m4a", "opus", "m3u", "m3u8", "pls",
                    "json",
                ],
            )
            .add_filter("All Files", &["*"])
            .pick_files();

        if let Some(paths) = files {
            self.enqueue_paths(ctx, paths, true);
        }
    }

    fn open_subtitle_dialog(&mut self) {
        let file = rfd::FileDialog::new()
            .set_title("Load Subtitle File")
            .add_filter(
                "Subtitles",
                &["srt", "ass", "ssa", "vtt", "sub", "sup", "smi"],
            )
            .add_filter("All Files", &["*"])
            .pick_file();

        if let Some(path) = file {
            match self.player.add_subtitle_file(&path) {
                Ok(()) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "subtitle".to_string());
                    self.show_osd(format!("Subtitle loaded: {name}"));
                }
                Err(e) => {
                    self.show_osd(format!("Subtitle error: {e}"));
                }
            }
        }
    }

    fn enqueue_paths(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, play_first: bool) {
        let mut first_media_idx = None;
        let mut loaded_subs = 0usize;

        for path in paths {
            if is_subtitle_file(&path) && self.player.state.is_loaded {
                if self.player.add_subtitle_file(&path).is_ok() {
                    loaded_subs += 1;
                }
                continue;
            }
            let item = MediaItem::from_path(&path);
            let idx = self.playlist.push(item);
            if first_media_idx.is_none() {
                first_media_idx = Some(idx);
            }
        }

        if let Some(idx) = first_media_idx {
            let should_play = play_first || !self.player.state.is_loaded;
            self.start_or_probe_item(ctx, idx, should_play);
            if !should_play {
                self.show_osd("Added to playlist");
            }
        } else if loaded_subs > 0 {
            self.show_osd(format!("Loaded {loaded_subs} subtitle track(s)"));
        }
    }

    fn open_stream_url(
        &mut self,
        ctx: &egui::Context,
        url: String,
        title: Option<String>,
        play_now: bool,
    ) {
        let raw_trimmed = url.trim().to_string();
        if raw_trimmed.is_empty() {
            return;
        }
        if !security::is_safe_network_stream_url(&raw_trimmed) {
            self.show_osd(
                "Unsupported URL scheme — use http://, https://, rtsp://, or rtmp://",
            );
            return;
        }
        if self.enforce_vpn_kill_switch(&raw_trimmed) {
            return;
        }

        // Automatically map `famelack.com/tv/<country>[/<nanoid>]` page links into their
        // backing JSON channel feed and preserve the target channel nanoid for auto-selection.
        let (trimmed, effective_title, initial_channel_id) =
            if let Some(famelack) = rewrite_famelack_page_url(&raw_trimmed) {
                let chosen_title = match title {
                    Some(t) if !t.trim().is_empty() => Some(t),
                    _ => Some(famelack.default_title),
                };
                (
                    famelack.feed_url,
                    chosen_title,
                    famelack.initial_channel_id,
                )
            } else {
                (raw_trimmed, title, None)
            };

        self.player
            .apply_stream_options(&trimmed, &self.saved.network, None);
        self.player.set_http_proxy(self.vpn.active_proxy_url());
        let idx = if let Some(existing) = self.playlist.items.iter().position(|it| it.uri == trimmed)
        {
            let existing_title = self.playlist.items[existing].title.clone();
            self.saved.record_stream(&trimmed, &existing_title);
            existing
        } else {
            let item = MediaItem::from_uri(trimmed, effective_title);
            self.saved.record_stream(&item.uri, &item.title);
            self.playlist.push(item)
        };
        let should_play = play_now || !self.player.state.is_loaded;
        self.start_or_probe_item_with_target(ctx, idx, should_play, initial_channel_id);
        if !should_play {
            self.show_osd("Stream added to playlist");
        }
    }

    /// Probes M3U/M3U8/PLS/Famelack JSON feeds on a background thread so multi-channel IPTV
    /// playlists are parsed into selectable channels without blocking the UI; regular streams play immediately.
    fn start_or_probe_item(&mut self, ctx: &egui::Context, idx: usize, play_now: bool) {
        self.start_or_probe_item_with_target(ctx, idx, play_now, None);
    }

    fn start_or_probe_item_with_target(
        &mut self,
        ctx: &egui::Context,
        idx: usize,
        play_now: bool,
        initial_channel_id: Option<String>,
    ) {
        let Some((uri, title, has_channels)) = self
            .playlist
            .items
            .get(idx)
            .map(|it| (it.uri.clone(), it.title.clone(), !it.channels.is_empty()))
        else {
            return;
        };
        if self.enforce_vpn_kill_switch(&uri) {
            return;
        }

        if !has_channels && looks_like_playlist_feed(&uri) {
            if self.probing_feed_uris.contains(&uri) {
                if play_now {
                    self.playlist.current = Some(idx);
                    self.show_osd(format!("Still loading feed: {title}"));
                }
                return;
            }
            let ua = if self.saved.network.user_agent.trim().is_empty() {
                None
            } else {
                Some(self.saved.network.user_agent.clone())
            };
            let proxy = self.vpn.active_proxy_url().map(str::to_string);
            let tx = self.probe_tx.clone();
            let egui_ctx = ctx.clone();
            self.probing_feeds += 1;
            self.probing_feed_uris.insert(uri.clone());
            if play_now {
                self.playlist.current = Some(idx);
                self.show_osd(format!("Checking feed channels: {title}"));
            }
            std::thread::spawn(move || {
                let channels = probe_feed_channels(&uri, ua.as_deref(), proxy.as_deref())
                    .ok()
                    .flatten();
                let _ = tx.send(FeedProbeResult {
                    playlist_idx: idx,
                    uri,
                    play_now,
                    initial_channel_id,
                    channels,
                });
                egui_ctx.request_repaint();
            });
            return;
        }

        if has_channels {
            if let Some(ref target_id) = initial_channel_id {
                if let Some(ch_idx) = self.playlist.items.get(idx).and_then(|it| {
                    it.channels
                        .iter()
                        .position(|c| c.tvg_id.as_deref() == Some(target_id.as_str()))
                }) {
                    self.show_channels = true;
                    if play_now {
                        self.select_feed_channel(idx, ch_idx);
                    } else if let Some(it) = self.playlist.items.get_mut(idx) {
                        it.active_channel = Some(ch_idx);
                    }
                    return;
                }
            }
        }

        if play_now {
            self.play_playlist_index(idx);
        }
    }

    fn poll_feed_probes(&mut self) {
        while let Ok(res) = self.probe_rx.try_recv() {
            self.probing_feeds = self.probing_feeds.saturating_sub(1);
            self.probing_feed_uris.remove(&res.uri);
            let Some(item) = self.playlist.items.get_mut(res.playlist_idx) else {
                continue;
            };
            // Ensure playlist index wasn't shifted/removed while probing.
            if item.uri != res.uri {
                continue;
            }
            if let Some(channels) = res.channels {
                let count = channels.len();
                let feed_title = item.title.clone();
                let matched_idx = res.initial_channel_id.as_deref().and_then(|target_id| {
                    channels
                        .iter()
                        .position(|c| c.tvg_id.as_deref() == Some(target_id))
                });
                item.set_channels(channels);
                if let Some(ch_idx) = matched_idx {
                    item.active_channel = Some(ch_idx);
                }
                if res.play_now {
                    self.channel_country_filter = None;
                    self.channel_group_filter = None;
                    self.channel_search.clear();
                    self.show_channels = true;
                    self.show_osd(format!("Loaded feed with {count} channels"));
                    self.play_playlist_index(res.playlist_idx);
                } else {
                    self.show_osd(format!("Indexed {count} channels from {feed_title}"));
                }
            } else if res.play_now {
                // Not an IPTV M3U list (e.g. HLS manifest): hand directly to libmpv.
                self.play_playlist_index(res.playlist_idx);
            }
        }
    }

    fn load_all_unloaded_feeds(&mut self, ctx: &egui::Context) {
        if self.vpn_blocks_network() {
            self.show_osd("VPN Kill Switch active — connect VPN first");
            self.show_vpn_modal = true;
            return;
        }
        let unloaded: Vec<usize> = self
            .playlist
            .items
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                it.channels.is_empty()
                    && looks_like_playlist_feed(&it.uri)
                    && !self.probing_feed_uris.contains(&it.uri)
            })
            .map(|(idx, _)| idx)
            .collect();
        let count = unloaded.len();
        for idx in unloaded {
            self.start_or_probe_item(ctx, idx, false);
        }
        if count > 0 {
            self.show_osd(format!("Indexing {count} feed(s) in background…"));
        }
    }

    fn trigger_youtube_search(&mut self, ctx: &egui::Context) {
        let query = self.search_query_input.trim().to_string();
        if query.is_empty() {
            self.search_yt_results.clear();
            self.search_yt_error = None;
            self.search_yt_loading = false;
            return;
        }
        if self.vpn_blocks_network() {
            self.search_yt_error = Some("VPN Kill Switch active — connect VPN first".to_string());
            self.search_yt_loading = false;
            self.show_vpn_modal = true;
            return;
        }
        self.yt_search_seq = self.yt_search_seq.wrapping_add(1);
        let seq = self.yt_search_seq;
        let live_only = self.search_yt_live_only;
        let proxy = self.vpn.active_proxy_url().map(str::to_string);
        let tx = self.yt_search_tx.clone();
        let egui_ctx = ctx.clone();

        self.search_yt_loading = true;
        self.search_yt_error = None;
        self.search_yt_last_query = query.clone();
        self.search_yt_last_live_only = live_only;

        std::thread::spawn(move || {
            let result = youtube::search_youtube(&query, live_only, proxy.as_deref(), 20);
            let _ = tx.send(YouTubeSearchResponse {
                seq,
                query,
                live_only,
                result,
            });
            egui_ctx.request_repaint();
        });
    }

    fn poll_youtube_searches(&mut self) {
        while let Ok(resp) = self.yt_search_rx.try_recv() {
            if resp.seq != self.yt_search_seq {
                continue;
            }
            self.search_yt_loading = false;
            self.search_yt_last_query = resp.query;
            self.search_yt_last_live_only = resp.live_only;
            match resp.result {
                Ok(items) => {
                    self.search_yt_results = items;
                    self.search_yt_error = None;
                }
                Err(err) => {
                    self.search_yt_results.clear();
                    self.search_yt_error = Some(err);
                }
            }
        }
    }

    fn poll_youtube_resolutions(&mut self) {
        while let Ok(res) = self.yt_rx.try_recv() {
            // Discard stale resolutions if the user switched channels or stopped playback.
            if res.seq != self.playback_request_seq {
                continue;
            }
            self.resolving_youtube = false;
            if self.vpn_blocks_network() {
                self.show_osd("VPN Kill Switch active — connect VPN first");
                self.show_vpn_modal = true;
                continue;
            }
            match res.result {
                Ok(resolved) => {
                    let hdrs = StreamHeaders {
                        user_agent: Some(resolved.user_agent),
                        referrer: None,
                        origin: None,
                    };
                    self.player.apply_stream_options(
                        &resolved.playback_url,
                        &self.saved.network,
                        Some(&hdrs),
                    );
                    self.player.set_http_proxy(self.vpn.active_proxy_url());
                    if let Err(err) = self.player.load_media(&resolved.playback_url) {
                        self.working_channels.remove(&res.source_uri);
                        self.saved.mark_channel_failed(&res.source_uri, &err);
                        self.player.state.last_error = Some(err.clone());
                        let prefix = if res.is_channel_switch {
                            "Channel error"
                        } else {
                            "Error"
                        };
                        self.show_osd(format!("{prefix}: {err}"));
                    } else {
                        if let Ok(r) = self.renderer.lock() {
                            r.mark_dirty();
                        }
                        let suffix = resolved
                            .quality_label
                            .as_deref()
                            .map(|q| format!(" ({q})"))
                            .unwrap_or_default();
                        let prefix = if res.is_channel_switch {
                            "Channel"
                        } else {
                            "Loading"
                        };
                        self.show_osd(format!("{prefix}: {}{suffix}", res.display_name));
                    }
                }
                Err(err) => {
                    self.working_channels.remove(&res.source_uri);
                    self.saved.mark_channel_failed(&res.source_uri, &err);
                    self.player.state.last_error = Some(err.clone());
                    self.show_osd(format!("{}: {err}", res.display_name));
                }
            }
        }
    }

    fn dispatch_playback(
        &mut self,
        target_uri: &str,
        headers: Option<&StreamHeaders>,
        display_name: &str,
        is_network: bool,
        is_channel_switch: bool,
    ) {
        self.playback_request_seq = self.playback_request_seq.wrapping_add(1);
        self.resolving_youtube = false;

        if youtube::is_youtube_url(target_uri) {
            if let Some(prev) = self.dash_bridge.take() {
                prev.shutdown();
            }
            let seq = self.playback_request_seq;
            let source_uri = target_uri.to_string();
            let proxy = self.vpn.active_proxy_url().map(str::to_string);
            let display = display_name.to_string();
            let tx = self.yt_tx.clone();
            let egui_ctx = self.egui_ctx.clone();
            self.resolving_youtube = true;
            self.show_osd(format!("Resolving YouTube Live: {display}…"));
            std::thread::spawn(move || {
                let result = youtube::resolve_youtube_stream(&source_uri, proxy.as_deref());
                let _ = tx.send(YouTubeResolveResult {
                    seq,
                    source_uri,
                    display_name: display,
                    is_channel_switch,
                    result,
                });
                egui_ctx.request_repaint();
            });
            return;
        }

        let playback_uri = match self.prepare_playback_uri(target_uri, headers) {
            Ok(u) => u,
            Err(err) => {
                self.player.state.last_error = Some(err.clone());
                let prefix = if is_channel_switch {
                    "Channel error"
                } else {
                    "Error"
                };
                self.show_osd(format!("{prefix}: {err}"));
                return;
            }
        };
        if is_network {
            self.player
                .apply_stream_options(&playback_uri, &self.saved.network, headers);
            if is_dash_mpd_url(target_uri) {
                // Localhost bridge handles upstream proxy directly; keep libmpv direct for 127.0.0.1.
                self.player.set_http_proxy(None);
            } else {
                self.player.set_http_proxy(self.vpn.active_proxy_url());
            }
        }
        if let Err(err) = self.player.load_media(&playback_uri) {
            self.player.state.last_error = Some(err.clone());
            let prefix = if is_channel_switch {
                "Channel error"
            } else {
                "Error"
            };
            self.show_osd(format!("{prefix}: {err}"));
        } else {
            if let Ok(r) = self.renderer.lock() {
                r.mark_dirty();
            }
            let prefix = if is_channel_switch {
                "Channel"
            } else {
                "Loading"
            };
            self.show_osd(format!("{prefix}: {display_name}"));
        }
    }

    /// If `uri` is an MPEG-DASH `.mpd` manifest, spin up a local fMP4 HLS v7 bridge so `libmpv`
    /// can play it natively with hardware decoding even when FFmpeg lacks `libxml2`/`dash`.
    fn prepare_playback_uri(
        &mut self,
        uri: &str,
        headers: Option<&StreamHeaders>,
    ) -> Result<String, String> {
        if let Some(prev) = self.dash_bridge.take() {
            prev.shutdown();
        }
        if is_dash_mpd_url(uri) {
            let hdrs = headers.cloned().unwrap_or_default();
            let proxy = self.vpn.active_proxy_url().map(str::to_string);
            let bridge = DashToHlsBridge::start(uri.to_string(), hdrs, proxy)?;
            let master = bridge.master_url().to_string();
            self.dash_bridge = Some(bridge);
            Ok(master)
        } else {
            Ok(uri.to_string())
        }
    }

    fn play_playlist_index(&mut self, idx: usize) {
        let Some(item) = self.playlist.items.get(idx).cloned() else {
            return;
        };
        let target_uri = item.active_playback_uri().to_string();
        if self.enforce_vpn_kill_switch(&target_uri) {
            return;
        }
        self.playlist.current = Some(idx);
        self.channel_country_filter = None;
        self.channel_group_filter = None;
        let headers = item
            .active_channel
            .and_then(|c| item.channels.get(c))
            .map(|ch| StreamHeaders {
                user_agent: ch.user_agent.clone(),
                referrer: ch.referrer.clone(),
                origin: ch.origin.clone(),
            });
        let is_network = item.kind.is_network() || MediaKind::detect(&target_uri).is_network();
        let display_name = item.active_display_title();
        self.dispatch_playback(&target_uri, headers.as_ref(), &display_name, is_network, false);
    }

    fn select_feed_channel(&mut self, playlist_idx: usize, channel_idx: usize) {
        let Some(item) = self.playlist.items.get(playlist_idx) else {
            return;
        };
        if channel_idx >= item.channels.len() {
            return;
        }
        let ch = item.channels[channel_idx].clone();
        let ch_name = ch.name.clone();
        let ch_url = ch.url.clone();
        if self.enforce_vpn_kill_switch(&ch_url) {
            return;
        }
        if let Some(item_mut) = self.playlist.items.get_mut(playlist_idx) {
            item_mut.active_channel = Some(channel_idx);
        }
        self.playlist.current = Some(playlist_idx);
        let headers = StreamHeaders {
            user_agent: ch.user_agent,
            referrer: ch.referrer,
            origin: ch.origin,
        };
        self.dispatch_playback(&ch_url, Some(&headers), &ch_name, true, true);
    }

    /// Zap forward or backward through channels on the active stream/feed (PageUp / PageDown).
    fn zap_channel(&mut self, delta: isize) {
        // 1. Multi-channel M3U / PLS feed on current playlist item
        if let Some(pl_idx) = self.playlist.current {
            if let Some(item) = self.playlist.items.get(pl_idx) {
                let len = item.channels.len();
                if len > 1 {
                    let cur = item.active_channel.unwrap_or(0) as isize;
                    let next = (cur + delta).rem_euclid(len as isize) as usize;
                    self.select_feed_channel(pl_idx, next);
                    return;
                }
            }
        }

        // 2. Multi-program MPEG-TS / multi-variant HLS editions inside the active stream
        if self.player.state.editions.len() > 1 {
            let len = self.player.state.editions.len();
            let cur_pos = self
                .player
                .state
                .current_edition
                .and_then(|cid| self.player.state.editions.iter().position(|e| e.id == cid))
                .unwrap_or(0) as isize;
            let next_pos = (cur_pos + delta).rem_euclid(len as isize) as usize;
            let target = self.player.state.editions[next_pos].clone();
            self.player.set_edition(target.id);
            if let Ok(r) = self.renderer.lock() {
                r.mark_dirty();
            }
            self.show_osd(format!("Channel: {}", target.display_label()));
            return;
        }

        // 3. mpv-expanded internal playlist
        if self.player.state.mpv_playlist.len() > 1 {
            let len = self.player.state.mpv_playlist.len();
            let cur = self.player.state.mpv_playlist_pos.unwrap_or(0) as isize;
            let next = (cur + delta).rem_euclid(len as isize) as usize;
            let label = self.player.state.mpv_playlist[next].display_label(next);
            self.player.set_mpv_playlist_pos(next);
            self.show_osd(format!("Channel: {label}"));
        }
    }

    fn play_next(&mut self, auto_advance: bool) {
        if let Some(idx) = self.playlist.next_index(auto_advance) {
            self.play_playlist_index(idx);
        }
    }

    fn play_prev(&mut self) {
        if self.player.state.time_pos > 3.0 && !self.player.state.is_live_stream() {
            self.player.seek_absolute(0.0);
            self.show_osd("Restarted track");
            return;
        }
        if let Some(idx) = self.playlist.prev_index() {
            self.play_playlist_index(idx);
        }
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.fullscreen));
        self.last_pointer_move = Instant::now();
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.show_stream_modal
            || self.show_search_modal
            || self.show_vpn_modal
            || self.show_vpn_quick_picker
        {
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                self.show_stream_modal = false;
                self.show_search_modal = false;
                self.show_vpn_modal = false;
                self.show_vpn_quick_picker = false;
            }
            return;
        }

        let cmd_k = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K));
        if cmd_k {
            self.show_search_modal = true;
            self.focus_search_input = true;
            return;
        }

        let cmd_o = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::O));
        if cmd_o {
            self.open_file_dialog(ctx);
            return;
        }

        let cmd_n = ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::N));
        if cmd_n {
            self.show_stream_modal = true;
            self.focus_stream_input = true;
            return;
        }

        if ctx.wants_keyboard_input() {
            return;
        }

        ctx.input(|i| {
            if i.key_pressed(Key::Space) && self.player.state.is_loaded {
                self.player.toggle_pause();
                let label = if self.player.state.paused {
                    "Paused"
                } else {
                    "Playing"
                };
                self.show_osd(label);
            }
            if i.key_pressed(Key::ArrowRight) && self.player.state.is_loaded {
                let delta = if i.modifiers.shift { 30.0 } else { 5.0 };
                self.player.seek_relative(delta);
                self.show_osd(format!("Seek +{delta:.0}s"));
            }
            if i.key_pressed(Key::ArrowLeft) && self.player.state.is_loaded {
                let delta = if i.modifiers.shift { -30.0 } else { -5.0 };
                self.player.seek_relative(delta);
                self.show_osd(format!("Seek {delta:.0}s"));
            }
            if i.key_pressed(Key::ArrowUp) {
                let v = (self.player.state.volume + 5.0).min(150.0);
                self.player.set_volume(v);
                self.saved.volume = v;
                self.show_osd(format!("Volume: {:.0}%", v));
            }
            if i.key_pressed(Key::ArrowDown) {
                let v = (self.player.state.volume - 5.0).max(0.0);
                self.player.set_volume(v);
                self.saved.volume = v;
                self.show_osd(format!("Volume: {:.0}%", v));
            }
            if i.key_pressed(Key::PageUp) {
                self.zap_channel(-1);
            }
            if i.key_pressed(Key::PageDown) {
                self.zap_channel(1);
            }
            if i.key_pressed(Key::M) {
                self.player.toggle_mute();
                self.show_osd(if self.player.state.mute {
                    "Muted"
                } else {
                    "Unmuted"
                });
            }
            if i.key_pressed(Key::F) {
                self.toggle_fullscreen(ctx);
            }
            if i.key_pressed(Key::Escape) && self.fullscreen {
                self.toggle_fullscreen(ctx);
            }
            if i.key_pressed(Key::P) {
                self.show_playlist = !self.show_playlist;
            }
            if i.key_pressed(Key::C) {
                self.show_channels = !self.show_channels;
            }
            if i.key_pressed(Key::V) {
                self.show_vpn_modal = !self.show_vpn_modal;
            }
            if i.key_pressed(Key::OpenBracket) && self.player.state.is_loaded {
                let s = (self.player.state.speed - 0.25).max(0.25);
                self.player.set_speed(s);
                self.show_osd(format!("Speed: {s:.2}x"));
            }
            if i.key_pressed(Key::CloseBracket) && self.player.state.is_loaded {
                let s = (self.player.state.speed + 0.25).min(4.0);
                self.player.set_speed(s);
                self.show_osd(format!("Speed: {s:.2}x"));
            }
            if i.key_pressed(Key::Backspace) && self.player.state.is_loaded {
                self.player.set_speed(1.0);
                self.show_osd("Speed: 1.00x");
            }
            if i.key_pressed(Key::Period) && self.player.state.is_loaded {
                self.player.frame_step();
                self.show_osd("Frame +1");
            }
            if i.key_pressed(Key::Comma) && self.player.state.is_loaded {
                self.player.frame_back_step();
                self.show_osd("Frame -1");
            }
        });
    }

    fn handle_file_drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            self.enqueue_paths(ctx, dropped, true);
        }
    }

    fn show_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar")
            .frame(
                Frame::new()
                    .fill(BG_PANEL)
                    .inner_margin(Margin::symmetric(14, 9))
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 5.0;

                    Frame::new()
                        .fill(ACCENT_GLASS)
                        .stroke(Stroke::new(1.0_f32, BORDER_SPECULAR))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::symmetric(8, 3))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                paint_subeplay_emblem(ui, 15.0);
                                ui.label(
                                    RichText::new("SubePlay")
                                        .strong()
                                        .color(TEXT_PRIMARY)
                                        .size(13.0),
                                );
                            });
                        });
                    ui.add_space(2.0);

                    if styled_button(ui, "📂", false)
                        .on_hover_text("Open local media or M3U/PLS channel playlist (Cmd/Ctrl+O)")
                        .clicked()
                    {
                        self.open_file_dialog(ctx);
                    }

                    if styled_button(ui, "🔍 Search", false)
                        .on_hover_text("Search across all Live TV feeds & YouTube Live (Cmd/Ctrl+K)")
                        .clicked()
                    {
                        self.show_search_modal = true;
                        self.focus_search_input = true;
                    }

                    if styled_button(ui, "🌐 Stream", true)
                        .on_hover_text("Open HTTP / HLS / DASH / RTSP / RTMP / IPTV M3U feed (Cmd/Ctrl+N)")
                        .clicked()
                    {
                        self.show_stream_modal = true;
                        self.focus_stream_input = true;
                    }

                    ui.separator();

                    // Channels quick menu (Feed Channels, Stream Programs/Editions, Video Tracks, mpv Playlist)
                    let ch_count = self.active_channel_count();
                    let ch_label = if ch_count > 1 {
                        format!("📺 Channels ({ch_count})")
                    } else {
                        "📺 Channels".to_string()
                    };
                    let ch_color = if ch_count > 1 { FEED_CYAN } else { TEXT_PRIMARY };

                    let mut select_feed_ch: Option<(usize, usize)> = None;
                    let mut select_edition: Option<(i64, String)> = None;
                    let mut select_vid: Option<(Option<i64>, String)> = None;
                    let mut select_mpv_pl: Option<(usize, String)> = None;
                    let mut open_channels_sidebar = false;

                    ui.menu_button(RichText::new(ch_label).size(12.5).color(ch_color), |ui| {
                        if ui
                            .button(if self.show_channels {
                                "Hide Channels Sidebar (C)"
                            } else {
                                "Open Channels Sidebar (C)..."
                            })
                            .clicked()
                        {
                            open_channels_sidebar = true;
                            ui.close_menu();
                        }

                        // 1. Multi-channel M3U / PLS feed channels on current stream
                        if let Some(pl_idx) = self.playlist.current {
                            if let Some(item) = self.playlist.items.get(pl_idx) {
                                if !item.channels.is_empty() {
                                    ui.separator();
                                    ui.label(
                                        RichText::new(format!(
                                            "Feed Channels ({})",
                                            item.channels.len()
                                        ))
                                        .size(11.0)
                                        .color(TEXT_MUTED),
                                    );
                                    for (c_idx, ch) in item.channels.iter().take(20).enumerate() {
                                        let selected = item.active_channel == Some(c_idx);
                                        let lbl = match &ch.number {
                                            Some(num) => format!("{num}. {} [{}]", ch.name, ch.group),
                                            None => format!("{} [{}]", ch.name, ch.group),
                                        };
                                        if ui.selectable_label(selected, lbl).clicked() {
                                            select_feed_ch = Some((pl_idx, c_idx));
                                            ui.close_menu();
                                        }
                                    }
                                    if item.channels.len() > 20 {
                                        ui.label(
                                            RichText::new(format!(
                                                "… {} more in Channels Sidebar",
                                                item.channels.len() - 20
                                            ))
                                            .size(11.0)
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                }
                            }
                        }

                        // 2. Stream Programs / Channels / Variants (MPEG-TS programs & HLS editions)
                        if !self.player.state.editions.is_empty() {
                            ui.separator();
                            ui.label(
                                RichText::new(format!(
                                    "Stream Programs / Channels ({})",
                                    self.player.state.editions.len()
                                ))
                                .size(11.0)
                                .color(TEXT_MUTED),
                            );
                            for ed in &self.player.state.editions {
                                let selected = self.player.state.current_edition == Some(ed.id);
                                let lbl = ed.display_label();
                                if ui.selectable_label(selected, &lbl).clicked() {
                                    select_edition = Some((ed.id, lbl));
                                    ui.close_menu();
                                }
                            }
                        }

                        // 3. Video Tracks / Camera Angles inside current stream
                        let vtracks: Vec<_> = self
                            .player
                            .state
                            .video_tracks()
                            .into_iter()
                            .cloned()
                            .collect();
                        if vtracks.len() > 1 {
                            ui.separator();
                            ui.label(
                                RichText::new(format!("Video Tracks ({})", vtracks.len()))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            );
                            for tr in &vtracks {
                                let lbl = tr.display_label();
                                if ui.selectable_label(tr.selected, &lbl).clicked() {
                                    select_vid = Some((Some(tr.id), lbl));
                                    ui.close_menu();
                                }
                            }
                        }

                        // 4. mpv-expanded network playlist entries
                        if self.player.state.mpv_playlist.len() > 1 {
                            ui.separator();
                            ui.label(
                                RichText::new(format!(
                                    "Stream Playlist ({})",
                                    self.player.state.mpv_playlist.len()
                                ))
                                .size(11.0)
                                .color(TEXT_MUTED),
                            );
                            for (idx, entry) in
                                self.player.state.mpv_playlist.iter().take(20).enumerate()
                            {
                                let selected = self.player.state.mpv_playlist_pos == Some(idx);
                                let lbl = entry.display_label(idx);
                                if ui.selectable_label(selected, &lbl).clicked() {
                                    select_mpv_pl = Some((idx, lbl));
                                    ui.close_menu();
                                }
                            }
                        }

                        if ch_count == 0 {
                            ui.separator();
                            ui.label(
                                RichText::new("No channels detected on current stream")
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                            );
                        }
                    });

                    if open_channels_sidebar {
                        self.show_channels = !self.show_channels;
                    }
                    if let Some((pl_idx, c_idx)) = select_feed_ch {
                        self.select_feed_channel(pl_idx, c_idx);
                    }
                    if let Some((ed_id, lbl)) = select_edition {
                        self.player.set_edition(ed_id);
                        if let Ok(r) = self.renderer.lock() {
                            r.mark_dirty();
                        }
                        self.show_osd(format!("Channel: {lbl}"));
                    }
                    if let Some((vid, lbl)) = select_vid {
                        self.player.set_video_track(vid);
                        if let Ok(r) = self.renderer.lock() {
                            r.mark_dirty();
                        }
                        self.show_osd(format!("Video: {lbl}"));
                    }
                    if let Some((pos, lbl)) = select_mpv_pl {
                        self.player.set_mpv_playlist_pos(pos);
                        self.show_osd(format!("Channel: {lbl}"));
                    }

                    // Video menu (Aspect Ratio, Rotation, Fit/Fill, Deinterlace, Hardware Decoding)
                    ui.menu_button(RichText::new("Video").size(12.5), |ui| {
                        ui.label(RichText::new("Aspect Ratio").size(11.0).color(TEXT_MUTED));
                        for &aspect in AspectOverride::ALL {
                            if ui
                                .selectable_label(
                                    self.player.state.aspect_override == aspect,
                                    aspect.label(),
                                )
                                .clicked()
                            {
                                self.player.set_aspect_override(aspect);
                                if let Ok(r) = self.renderer.lock() {
                                    r.mark_dirty();
                                }
                                self.show_osd(format!("Aspect: {}", aspect.label()));
                                ui.close_menu();
                            }
                        }

                        ui.separator();
                        let mut fill = self.player.state.fill_crop;
                        if ui.checkbox(&mut fill, "Fill Window (Crop)").changed() {
                            self.player.set_fill_crop(fill);
                            if let Ok(r) = self.renderer.lock() {
                                r.mark_dirty();
                            }
                            self.show_osd(if fill { "Scale: Fill / Crop" } else { "Scale: Fit" });
                        }

                        ui.separator();
                        ui.label(RichText::new("Rotation").size(11.0).color(TEXT_MUTED));
                        ui.horizontal(|ui| {
                            for deg in [0_i64, 90, 180, 270] {
                                if ui
                                    .selectable_label(
                                        self.player.state.rotation == deg,
                                        format!("{deg}°"),
                                    )
                                    .clicked()
                                {
                                    self.player.set_rotation(deg);
                                    if let Ok(r) = self.renderer.lock() {
                                        r.mark_dirty();
                                    }
                                    self.show_osd(format!("Rotation: {deg}°"));
                                    ui.close_menu();
                                }
                            }
                        });

                        ui.separator();
                        ui.label(RichText::new("Deinterlace").size(11.0).color(TEXT_MUTED));
                        ui.horizontal(|ui| {
                            for mode in [
                                DeinterlaceMode::Auto,
                                DeinterlaceMode::On,
                                DeinterlaceMode::Off,
                            ] {
                                if ui
                                    .selectable_label(
                                        self.player.state.deinterlace == mode,
                                        mode.label(),
                                    )
                                    .clicked()
                                {
                                    self.player.set_deinterlace(mode);
                                    self.show_osd(format!("Deinterlace: {}", mode.label()));
                                    ui.close_menu();
                                }
                            }
                        });

                        ui.separator();
                        ui.label(RichText::new("Decoder").size(11.0).color(TEXT_MUTED));
                        for mode in [HwdecMode::AutoSafe, HwdecMode::Software] {
                            if ui
                                .selectable_label(self.player.state.hwdec_mode == mode, mode.label())
                                .clicked()
                            {
                                self.player.set_hwdec_mode(mode);
                                self.show_osd(format!("Decoder: {}", mode.label()));
                                ui.close_menu();
                            }
                        }
                    });

                    // Audio Tracks dropdown
                    let audio_tracks: Vec<_> = self
                        .player
                        .state
                        .audio_tracks()
                        .into_iter()
                        .cloned()
                        .collect();
                    ui.menu_button(
                        RichText::new(format!("Audio ({})", audio_tracks.len())).size(12.5),
                        |ui| {
                            let none_selected = !audio_tracks.iter().any(|t| t.selected);
                            if ui.selectable_label(none_selected, "Disable Audio").clicked() {
                                self.player.set_audio_track(None);
                                self.show_osd("Audio disabled");
                                ui.close_menu();
                            }
                            if !audio_tracks.is_empty() {
                                ui.separator();
                            }
                            for track in &audio_tracks {
                                if ui
                                    .selectable_label(track.selected, track.display_label())
                                    .clicked()
                                {
                                    self.player.set_audio_track(Some(track.id));
                                    self.show_osd(format!("Audio: {}", track.display_label()));
                                    ui.close_menu();
                                }
                            }
                        },
                    );

                    // Subtitle Tracks dropdown
                    let sub_tracks: Vec<_> = self
                        .player
                        .state
                        .subtitle_tracks()
                        .into_iter()
                        .cloned()
                        .collect();
                    ui.menu_button(
                        RichText::new(format!("Subs ({})", sub_tracks.len())).size(12.5),
                        |ui| {
                            if ui.button("Load Subtitle File...").clicked() {
                                ui.close_menu();
                                self.open_subtitle_dialog();
                            }
                            ui.separator();
                            let none_selected = !sub_tracks.iter().any(|t| t.selected);
                            if ui.selectable_label(none_selected, "Off").clicked() {
                                self.player.set_subtitle_track(None);
                                self.show_osd("Subtitles off");
                                ui.close_menu();
                            }
                            for track in &sub_tracks {
                                if ui
                                    .selectable_label(track.selected, track.display_label())
                                    .clicked()
                                {
                                    self.player.set_subtitle_track(Some(track.id));
                                    self.show_osd(format!("Subtitle: {}", track.display_label()));
                                    ui.close_menu();
                                }
                            }
                        },
                    );

                    // Speed dropdown
                    let speed_label = format!("{:.2}x", self.player.state.speed);
                    ui.menu_button(RichText::new(speed_label).size(12.5), |ui| {
                        for &preset in SPEED_PRESETS {
                            let selected = (self.player.state.speed - preset).abs() < 0.01;
                            if ui
                                .selectable_label(selected, format!("{preset:.2}x"))
                                .clicked()
                            {
                                self.player.set_speed(preset);
                                self.show_osd(format!("Speed: {preset:.2}x"));
                                ui.close_menu();
                            }
                        }
                    });

                    // Right-aligned status + sidebar toggles + fullscreen
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let fs_label = if self.fullscreen { "✕ FS" } else { "⛶" };
                        if styled_button(ui, fs_label, self.fullscreen)
                            .on_hover_text("Toggle fullscreen (F)")
                            .clicked()
                        {
                            self.toggle_fullscreen(ctx);
                        }

                        let pl_label = format!("☰ {}", self.playlist.items.len());
                        if styled_button(ui, &pl_label, self.show_playlist)
                            .on_hover_text("Toggle streams & playlist sidebar (P)")
                            .clicked()
                        {
                            self.show_playlist = !self.show_playlist;
                        }

                        // Quick VPN Country / State / City location picker button
                        if self.vpn.has_expressvpn() {
                            let loc_btn_label = match &self.vpn.status {
                                VpnStatus::Connected {
                                    backend: VpnBackend::ExpressVpn { region_id, .. },
                                    compact_label,
                                    ..
                                } => {
                                    let flag = self
                                        .vpn
                                        .find_region(region_id)
                                        .map(|r| r.flag())
                                        .unwrap_or_else(|| "🌍".to_string());
                                    format!("{flag} {compact_label} ▾")
                                }
                                VpnStatus::Connecting {
                                    is_expressvpn: true,
                                    ..
                                } => "🌍 Connecting… ▾".to_string(),
                                _ => {
                                    if let Some(r) = self.vpn.find_region(&self.vpn_selected_region_id)
                                    {
                                        format!("{} {} ▾", r.flag(), r.compact_label())
                                    } else {
                                        "🌍 Location ▾".to_string()
                                    }
                                }
                            };
                            let loc_active = self.show_vpn_quick_picker;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(loc_btn_label)
                                            .size(12.0)
                                            .color(if loc_active {
                                                Color32::WHITE
                                            } else {
                                                TEXT_PRIMARY
                                            }),
                                    )
                                    .fill(if loc_active { ACCENT } else { BG_ELEVATED })
                                    .stroke(Stroke::new(
                                        1.0_f32,
                                        if loc_active {
                                            ACCENT_HOVER
                                        } else {
                                            BORDER_SUBTLE
                                        },
                                    ))
                                    .corner_radius(CornerRadius::same(9)),
                                )
                                .on_hover_text("Quick-pick VPN Country, State / Province & City")
                                .clicked()
                            {
                                self.show_vpn_quick_picker = !self.show_vpn_quick_picker;
                                if self.show_vpn_quick_picker
                                    && self.vpn.express_regions.is_empty()
                                    && !self.vpn.express_loading
                                {
                                    self.vpn.refresh_expressvpn(ctx.clone());
                                }
                            }
                        }

                        // Built-in VPN status pill (V)
                        let (vpn_label, vpn_fill, vpn_text, vpn_stroke, vpn_hover) =
                            match &self.vpn.status {
                                VpnStatus::Connected {
                                    backend,
                                    display_name,
                                    compact_label,
                                    external_ip,
                                    external_location,
                                    ..
                                } => {
                                    let mut hover = match backend {
                                        VpnBackend::ExpressVpn { protocol, .. } => format!(
                                            "ExpressVPN Connected: {display_name}\nProtocol: {}",
                                            expressvpn::protocol_label(protocol)
                                        ),
                                        VpnBackend::LocalProxy { .. } => {
                                            let (rx, tx) = self.vpn.traffic_bytes();
                                            format!(
                                                "VPN Connected: {display_name}\nTraffic: ↓ {}  ↑ {}",
                                                format_bytes(rx),
                                                format_bytes(tx)
                                            )
                                        }
                                    };
                                    if let Some(ip) = external_ip {
                                        hover.push_str(&format!("\nExternal IP: {ip}"));
                                    }
                                    if let Some(loc) = external_location {
                                        hover.push_str(&format!(" ({loc})"));
                                    }
                                    hover.push_str("\nClick to open VPN settings (V)");
                                    (
                                        format!("🛡 {compact_label}"),
                                        VPN_GREEN_BG,
                                        VPN_GREEN,
                                        Stroke::new(1.0_f32, VPN_GREEN),
                                        hover,
                                    )
                                }
                                VpnStatus::Connecting { display_name, .. } => (
                                    "🛡 Connecting…".to_string(),
                                    BG_ELEVATED,
                                    ACCENT,
                                    Stroke::new(1.0_f32, ACCENT),
                                    format!("Connecting to {display_name}… (V)"),
                                ),
                                VpnStatus::Disconnecting { display_name } => (
                                    "🛡 Disconnecting…".to_string(),
                                    BG_ELEVATED,
                                    ACCENT,
                                    Stroke::new(1.0_f32, ACCENT),
                                    format!("Disconnecting from {display_name}…"),
                                ),
                                VpnStatus::Error { message, .. } => (
                                    "🛡 VPN Error".to_string(),
                                    VPN_RED_BG,
                                    LIVE_RED,
                                    Stroke::new(1.0_f32, LIVE_RED),
                                    format!("VPN Error: {message}\nClick to manage VPN (V)"),
                                ),
                                VpnStatus::Disconnected => {
                                    if self.saved.vpn.kill_switch {
                                        (
                                            "🛡 VPN Off (KS)".to_string(),
                                            VPN_RED_BG,
                                            LIVE_RED,
                                            Stroke::new(1.0_f32, LIVE_RED),
                                            "Kill Switch ON — network streams blocked until VPN connects (V)".to_string(),
                                        )
                                    } else {
                                        (
                                            "🛡 VPN".to_string(),
                                            if self.show_vpn_modal { ACCENT } else { BG_ELEVATED },
                                            if self.show_vpn_modal { Color32::WHITE } else { TEXT_PRIMARY },
                                            Stroke::new(
                                                1.0_f32,
                                                if self.show_vpn_modal { ACCENT_HOVER } else { BORDER_SUBTLE },
                                            ),
                                            "VPN — ExpressVPN Locations + WireGuard / Proxy (V)".to_string(),
                                        )
                                    }
                                }
                            };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(vpn_label).size(12.5).color(vpn_text),
                                )
                                .fill(vpn_fill)
                                .stroke(vpn_stroke)
                                .corner_radius(CornerRadius::same(9)),
                            )
                            .on_hover_text(vpn_hover)
                            .clicked()
                        {
                            self.show_vpn_modal = !self.show_vpn_modal;
                            if self.show_vpn_modal {
                                self.show_vpn_quick_picker = false;
                            }
                        }

                        // Resolution, FPS, codec & HDR pill
                        if self.player.state.video_width > 0 && self.player.state.video_height > 0 {
                            let mut parts = vec![format!(
                                "{}×{}",
                                self.player.state.video_width, self.player.state.video_height
                            )];
                            if !self.player.state.video_codec.is_empty() {
                                if let Some(short) =
                                    self.player.state.video_codec.split_whitespace().next()
                                {
                                    parts.push(short.to_uppercase());
                                }
                            }
                            if self.player.state.video_fps > 0.5 {
                                parts.push(format!("{:.0}fps", self.player.state.video_fps.round()));
                            }
                            if self.player.state.is_hdr() {
                                parts.push("HDR".to_string());
                            }

                            let detail = format!(
                                "Pixel format: {}\nAudio codec: {}\nHW decoder: {}",
                                if self.player.state.video_pixfmt.is_empty() {
                                    "unknown"
                                } else {
                                    &self.player.state.video_pixfmt
                                },
                                if self.player.state.audio_codec.is_empty() {
                                    "none"
                                } else {
                                    &self.player.state.audio_codec
                                },
                                if self.player.state.hwdec_current.is_empty()
                                    || self.player.state.hwdec_current == "no"
                                {
                                    "software (CPU)"
                                } else {
                                    &self.player.state.hwdec_current
                                },
                            );

                            ui.label(
                                RichText::new(parts.join(" • "))
                                    .color(TEXT_MUTED)
                                    .size(11.5),
                            )
                            .on_hover_text(detail);
                        }
                    });
                });
            });
    }

    /// Left sidebar: unified per-stream channel selector for M3U/PLS IPTV feeds,
    /// multi-program MPEG-TS / HLS editions, multi-video tracks, and expanded playlists.
    fn show_channels_panel(&mut self, ctx: &egui::Context) {
        if !self.show_channels {
            return;
        }

        let mut switch_stream_idx: Option<usize> = None;
        let mut select_feed_ch: Option<(usize, usize)> = None;
        let mut toggle_fav_url: Option<String> = None;
        let mut clear_failed_now = false;
        let mut select_edition: Option<(i64, String)> = None;
        let mut select_vid: Option<(Option<i64>, String)> = None;
        let mut select_mpv_pl: Option<(usize, String)> = None;

        egui::SidePanel::left("channels_panel")
            .default_width(305.0)
            .min_width(235.0)
            .max_width(460.0)
            .frame(
                Frame::new()
                    .fill(BG_PANEL)
                    .inner_margin(Margin::same(12))
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("📺 Channels").strong().size(14.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Close (C)").clicked() {
                            self.show_channels = false;
                        }
                        if ui
                            .small_button("▼")
                            .on_hover_text("Next channel (PageDown)")
                            .clicked()
                        {
                            self.zap_channel(1);
                        }
                        if ui
                            .small_button("▲")
                            .on_hover_text("Previous channel (PageUp)")
                            .clicked()
                        {
                            self.zap_channel(-1);
                        }
                    });
                });

                // Quick 1-click feed selector pills (Japan Live TV / Global Live TV / custom feeds)
                if self.playlist.items.len() > 1 {
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(5.0, 5.0);
                        for (idx, item) in self.playlist.items.iter().enumerate().take(4) {
                            let is_cur = self.playlist.current == Some(idx);
                            let short_label = if item.uri == DEFAULT_STREAM_URL {
                                "🇯🇵 Japan TV".to_string()
                            } else if item.uri == GLOBAL_STREAM_URL {
                                if item.channels.is_empty() {
                                    "🌍 Global TV".to_string()
                                } else {
                                    format!("🌍 Global ({})", item.channels.len())
                                }
                            } else if !item.channels.is_empty() {
                                format!("{} ({})", item.title, item.channels.len())
                            } else {
                                item.title.clone()
                            };
                            if styled_button(ui, &short_label, is_cur)
                                .on_hover_text(&item.uri)
                                .clicked()
                                && (!is_cur || item.channels.is_empty())
                            {
                                switch_stream_idx = Some(idx);
                            }
                        }
                    });

                    if self.playlist.items.len() > 4 {
                        ui.add_space(4.0);
                        let cur_label = self
                            .playlist
                            .current_item()
                            .map(|it| it.title.clone())
                            .unwrap_or_else(|| "Select Stream / Feed".to_string());
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Feed:").size(11.5).color(TEXT_MUTED));
                            egui::ComboBox::from_id_salt("channels_feed_picker")
                                .selected_text(cur_label)
                                .width(ui.available_width())
                                .show_ui(ui, |ui| {
                                    for (idx, item) in self.playlist.items.iter().enumerate() {
                                        let selected = self.playlist.current == Some(idx);
                                        let suffix = if !item.channels.is_empty() {
                                            format!(" ({} ch)", item.channels.len())
                                        } else {
                                            String::new()
                                        };
                                        if ui
                                            .selectable_label(
                                                selected,
                                                format!(
                                                    "[{}] {}{}",
                                                    item.kind.badge(),
                                                    item.title,
                                                    suffix
                                                ),
                                            )
                                            .clicked()
                                        {
                                            switch_stream_idx = Some(idx);
                                        }
                                    }
                                });
                        });
                    }
                }

                ui.add_space(6.0);
                // Search filter
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.channel_search)
                            .hint_text("Search channel, country, or type (sports, news…)…")
                            .desired_width(ui.available_width() - 26.0),
                    );
                    if !self.channel_search.is_empty() && ui.small_button("×").clicked() {
                        self.channel_search.clear();
                    }
                });
                ui.separator();

                let query = self.channel_search.trim().to_ascii_lowercase();
                let mut rendered_any_section = false;

                // Section 1: Parsed M3U / PLS Feed Channels for active stream
                if let Some(pl_idx) = self.playlist.current {
                    if let Some(item) = self.playlist.items.get(pl_idx) {
                        if !item.channels.is_empty() {
                            rendered_any_section = true;

                            // 1A. Country filter dropdown (shown whenever a feed spans multiple countries)
                            let mut country_counts: BTreeMap<String, (String, usize)> =
                                BTreeMap::new();
                            for ch in &item.channels {
                                let name = ch.effective_country().to_string();
                                let entry = country_counts
                                    .entry(name)
                                    .or_insert_with(|| (ch.flag(), 0));
                                entry.1 += 1;
                            }

                            if country_counts.len() > 1 {
                                let selected_country_text = match &self.channel_country_filter {
                                    Some(c) => {
                                        let (flag, cnt) = country_counts
                                            .get(c)
                                            .cloned()
                                            .unwrap_or_else(|| ("🌍".to_string(), 0));
                                        format!("{flag} {c} ({cnt})")
                                    }
                                    None => format!(
                                        "🌍 All Countries ({} ch)",
                                        item.channels.len()
                                    ),
                                };
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Country:").size(11.5).color(TEXT_MUTED),
                                    );
                                    egui::ComboBox::from_id_salt("channels_country_filter")
                                        .selected_text(selected_country_text)
                                        .width(ui.available_width())
                                        .show_ui(ui, |ui| {
                                            if ui
                                                .selectable_value(
                                                    &mut self.channel_country_filter,
                                                    None,
                                                    format!(
                                                        "🌍 All Countries ({})",
                                                        item.channels.len()
                                                    ),
                                                )
                                                .changed()
                                            {
                                                self.channel_group_filter = None;
                                            }
                                            for (country, (flag, cnt)) in &country_counts {
                                                if ui
                                                    .selectable_value(
                                                        &mut self.channel_country_filter,
                                                        Some(country.clone()),
                                                        format!("{flag} {country} ({cnt})"),
                                                    )
                                                    .changed()
                                                {
                                                    self.channel_group_filter = None;
                                                }
                                            }
                                        });
                                });
                                ui.add_space(4.0);
                            }

                            // 1B. Channel Type / Category counts (scoped to the active Country filter!)
                            let mut cat_counts: BTreeMap<String, usize> = BTreeMap::new();
                            let mut country_matched_total = 0usize;
                            for ch in &item.channels {
                                if let Some(ref cf) = self.channel_country_filter {
                                    if ch.effective_country() != cf {
                                        continue;
                                    }
                                }
                                country_matched_total += 1;
                                for cat in ch.effective_categories() {
                                    *cat_counts.entry(cat.to_string()).or_insert(0) += 1;
                                }
                            }

                            if cat_counts.len() > 1 {
                                let selected_cat_text = match &self.channel_group_filter {
                                    Some(cat) => {
                                        let cnt = cat_counts.get(cat).copied().unwrap_or(0);
                                        format!("{cat} ({cnt})")
                                    }
                                    None => format!("All Types ({country_matched_total})"),
                                };
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Type:").size(11.5).color(TEXT_MUTED));
                                    egui::ComboBox::from_id_salt("channels_category_filter")
                                        .selected_text(selected_cat_text)
                                        .width(ui.available_width())
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut self.channel_group_filter,
                                                None,
                                                format!("All Types ({country_matched_total})"),
                                            );
                                            for (cat, cnt) in &cat_counts {
                                                ui.selectable_value(
                                                    &mut self.channel_group_filter,
                                                    Some(cat.clone()),
                                                    format!("{cat} ({cnt})"),
                                                );
                                            }
                                        });
                                });

                                // Quick-tap pills for popular categories present in this feed/country
                                const FEATURED_TYPES: &[&str] = &[
                                    "Direct HLS",
                                    "YouTube Live",
                                    "Sports",
                                    "News",
                                    "Movies",
                                    "Entertainment",
                                    "Music",
                                    "Kids",
                                    "Documentary",
                                    "Comedy",
                                    "Animation",
                                ];
                                let quick_cats: Vec<(&str, usize)> = FEATURED_TYPES
                                    .iter()
                                    .filter_map(|&c| cat_counts.get(c).map(|&n| (c, n)))
                                    .take(7)
                                    .collect();
                                if !quick_cats.is_empty() {
                                    ui.add_space(4.0);
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                        if ui
                                            .selectable_label(
                                                self.channel_group_filter.is_none(),
                                                "All",
                                            )
                                            .clicked()
                                        {
                                            self.channel_group_filter = None;
                                        }
                                        for (cat, cnt) in quick_cats {
                                            let active = self.channel_group_filter.as_deref()
                                                == Some(cat);
                                            if ui
                                                .selectable_label(active, format!("{cat} ({cnt})"))
                                                .clicked()
                                            {
                                                self.channel_group_filter = if active {
                                                    None
                                                } else {
                                                    Some(cat.to_string())
                                                };
                                            }
                                        }
                                    });
                                }
                                ui.add_space(4.0);
                            }

                            // 1C. Favorites & Failed-Channel status toggles
                            let fav_in_feed = item
                                .channels
                                .iter()
                                .filter(|c| self.saved.is_favorite_channel(&c.url))
                                .count();
                            let failed_in_feed = item
                                .channels
                                .iter()
                                .filter(|c| self.saved.failed_channels.contains_key(&c.url))
                                .count();
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(5.0, 4.0);
                                let fav_lbl = if fav_in_feed > 0 {
                                    format!("★ Favorites ({fav_in_feed})")
                                } else {
                                    "★ Favorites".to_string()
                                };
                                if styled_button(ui, &fav_lbl, self.channel_favorites_only)
                                    .on_hover_text("Show only starred favorite channels")
                                    .clicked()
                                {
                                    self.channel_favorites_only = !self.channel_favorites_only;
                                }
                                if failed_in_feed > 0 || self.hide_failed_channels {
                                    let fail_lbl = format!("Hide Failed ({failed_in_feed})");
                                    if styled_button(ui, &fail_lbl, self.hide_failed_channels)
                                        .on_hover_text(
                                            "Hide channels that previously failed to connect",
                                        )
                                        .clicked()
                                    {
                                        self.hide_failed_channels = !self.hide_failed_channels;
                                    }
                                    if failed_in_feed > 0
                                        && ui
                                            .small_button("Clear")
                                            .on_hover_text("Forget saved failed channel marks")
                                            .clicked()
                                    {
                                        clear_failed_now = true;
                                    }
                                }
                            });
                            ui.add_space(4.0);

                            // Collect matching channel indices fast for virtualized 60fps scrolling
                            let filtered_indices: Vec<usize> = item
                                .channels
                                .iter()
                                .enumerate()
                                .filter(|(_, ch)| {
                                    if self.channel_favorites_only
                                        && !self.saved.is_favorite_channel(&ch.url)
                                    {
                                        return false;
                                    }
                                    if self.hide_failed_channels
                                        && self.saved.failed_channels.contains_key(&ch.url)
                                    {
                                        return false;
                                    }
                                    if let Some(ref cf) = self.channel_country_filter {
                                        if ch.effective_country() != cf {
                                            return false;
                                        }
                                    }
                                    if let Some(ref gf) = self.channel_group_filter {
                                        if !ch
                                            .effective_categories()
                                            .iter()
                                            .any(|c| c.eq_ignore_ascii_case(gf))
                                        {
                                            return false;
                                        }
                                    }
                                    if !query.is_empty() {
                                        let in_name =
                                            ch.name.to_ascii_lowercase().contains(&query);
                                        let in_country = ch
                                            .effective_country()
                                            .to_ascii_lowercase()
                                            .contains(&query);
                                        let in_code = ch
                                            .country_code
                                            .as_deref()
                                            .unwrap_or("")
                                            .to_ascii_lowercase()
                                            .contains(&query);
                                        let in_cat = ch
                                            .effective_categories()
                                            .iter()
                                            .any(|c| c.to_ascii_lowercase().contains(&query));
                                        let in_num = ch
                                            .number
                                            .as_deref()
                                            .unwrap_or("")
                                            .to_ascii_lowercase()
                                            .contains(&query);
                                        if !(in_name || in_country || in_code || in_cat || in_num) {
                                            return false;
                                        }
                                    }
                                    true
                                })
                                .map(|(i, _)| i)
                                .collect();

                            let has_filters = self.channel_country_filter.is_some()
                                || self.channel_group_filter.is_some()
                                || self.channel_favorites_only
                                || self.hide_failed_channels
                                || !query.is_empty();
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Showing {} of {} channels",
                                        filtered_indices.len(),
                                        item.channels.len()
                                    ))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                                );
                                if has_filters {
                                    ui.with_layout(
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if ui.small_button("Reset").clicked() {
                                                self.channel_country_filter = None;
                                                self.channel_group_filter = None;
                                                self.channel_favorites_only = false;
                                                self.hide_failed_channels = false;
                                                self.channel_search.clear();
                                            }
                                        },
                                    );
                                }
                            });
                            ui.add_space(4.0);

                            if filtered_indices.is_empty() {
                                ui.add_space(12.0);
                                ui.label(
                                    RichText::new("No channels match the current filters.")
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                            } else {
                                let row_height = 48.0;
                                egui::ScrollArea::vertical()
                                    .id_salt("feed_channels_scroll")
                                    .auto_shrink([false, false])
                                    .show_rows(
                                        ui,
                                        row_height,
                                        filtered_indices.len(),
                                        |ui, row_range| {
                                            for row_idx in row_range {
                                                let c_idx = filtered_indices[row_idx];
                                                let ch = &item.channels[c_idx];
                                                let is_active =
                                                    item.active_channel == Some(c_idx);
                                                let is_working =
                                                    self.working_channels.contains(&ch.url);
                                                let failed_reason = self
                                                    .saved
                                                    .failed_channels
                                                    .get(&ch.url)
                                                    .cloned();
                                                let is_fav =
                                                    self.saved.is_favorite_channel(&ch.url);

                                                let row_bg = if is_active {
                                                    ACCENT_GLASS
                                                } else if failed_reason.is_some() {
                                                    VPN_RED_BG
                                                } else {
                                                    BG_ELEVATED
                                                };
                                                let border = if is_active {
                                                    ACCENT_HOVER
                                                } else if failed_reason.is_some() {
                                                    Color32::from_rgba_premultiplied(80, 22, 18, 90)
                                                } else {
                                                    BORDER_SUBTLE
                                                };

                                                Frame::new()
                                                    .fill(row_bg)
                                                    .corner_radius(CornerRadius::same(10))
                                                    .stroke(Stroke::new(1.0_f32, border))
                                                    .inner_margin(Margin::symmetric(9, 5))
                                                    .show(ui, |ui| {
                                                        ui.set_min_height(34.0);
                                                        ui.horizontal(|ui| {
                                                            ui.label(
                                                                RichText::new(ch.flag())
                                                                    .size(13.0),
                                                            );
                                                            ui.vertical(|ui| {
                                                                ui.spacing_mut().item_spacing.y =
                                                                    1.0;
                                                                let status_prefix = if is_active {
                                                                    "▶ "
                                                                } else if is_working {
                                                                    "● "
                                                                } else if failed_reason.is_some() {
                                                                    "⚠ "
                                                                } else {
                                                                    ""
                                                                };
                                                                let title_str = match &ch.number {
                                                                    Some(num) => format!(
                                                                        "{status_prefix}{num}. {}",
                                                                        ch.name
                                                                    ),
                                                                    None => format!(
                                                                        "{status_prefix}{}",
                                                                        ch.name
                                                                    ),
                                                                };
                                                                let title_color = if is_active {
                                                                    TEXT_PRIMARY
                                                                } else if failed_reason.is_some() {
                                                                    TEXT_MUTED
                                                                } else {
                                                                    TEXT_PRIMARY
                                                                };
                                                                let title = if is_active {
                                                                    RichText::new(title_str)
                                                                        .strong()
                                                                        .size(12.5)
                                                                        .color(title_color)
                                                                } else {
                                                                    RichText::new(title_str)
                                                                        .size(12.5)
                                                                        .color(title_color)
                                                                };
                                                                let cats_str = ch
                                                                    .effective_categories()
                                                                    .join(" · ");
                                                                let (subtitle, sub_color) =
                                                                    if let Some(ref reason) =
                                                                        failed_reason
                                                                    {
                                                                        (
                                                                            format!(
                                                                                "Failed: {reason}"
                                                                            ),
                                                                            LIVE_RED,
                                                                        )
                                                                    } else if is_working {
                                                                        (
                                                                            format!(
                                                                                "Online  •  {}  •  {cats_str}",
                                                                                ch.effective_country()
                                                                            ),
                                                                            VPN_GREEN,
                                                                        )
                                                                    } else {
                                                                        (
                                                                            format!(
                                                                                "{}  •  {cats_str}",
                                                                                ch.effective_country()
                                                                            ),
                                                                            TEXT_MUTED,
                                                                        )
                                                                    };

                                                                let mut hover = format!(
                                                                    "{}\nCountry: {}\nCategories: {cats_str}\n{}",
                                                                    ch.name,
                                                                    ch.effective_country(),
                                                                    ch.url
                                                                );
                                                                if let Some(ref reason) =
                                                                    failed_reason
                                                                {
                                                                    hover.push_str(&format!(
                                                                        "\nLast error: {reason}\nClick to retry"
                                                                    ));
                                                                }

                                                                let resp = ui
                                                                    .add(
                                                                        egui::Label::new(title)
                                                                            .truncate()
                                                                            .sense(Sense::click()),
                                                                    )
                                                                    .on_hover_text(&hover);
                                                                let sub_resp = ui
                                                                    .add(
                                                                        egui::Label::new(
                                                                            RichText::new(subtitle)
                                                                                .size(10.5)
                                                                                .color(sub_color),
                                                                        )
                                                                        .truncate()
                                                                        .sense(Sense::click()),
                                                                    )
                                                                    .on_hover_text(&hover);
                                                                if resp.clicked()
                                                                    || sub_resp.clicked()
                                                                {
                                                                    select_feed_ch =
                                                                        Some((pl_idx, c_idx));
                                                                }
                                                            });

                                                            ui.with_layout(
                                                                Layout::right_to_left(
                                                                    Align::Center,
                                                                ),
                                                                |ui| {
                                                                    if ui
                                                                        .add(
                                                                            egui::Button::new(
                                                                                RichText::new(
                                                                                    if is_fav {
                                                                                        "★"
                                                                                    } else {
                                                                                        "☆"
                                                                                    },
                                                                                )
                                                                                .size(12.0)
                                                                                .color(if is_fav {
                                                                                    ACCENT_HOVER
                                                                                } else {
                                                                                    TEXT_MUTED
                                                                                }),
                                                                            )
                                                                            .frame(false),
                                                                        )
                                                                        .on_hover_text(if is_fav {
                                                                            "Remove from favorites"
                                                                        } else {
                                                                            "Star favorite channel"
                                                                        })
                                                                        .clicked()
                                                                    {
                                                                        toggle_fav_url =
                                                                            Some(ch.url.clone());
                                                                    }
                                                                },
                                                            );
                                                        });
                                                    });
                                            }
                                        },
                                    );
                            }
                        }
                    }
                }

                // Section 2: Stream Programs / Editions (Multi-program MPEG-TS & HLS variants)
                if !self.player.state.editions.is_empty() {
                    rendered_any_section = true;
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "Stream Programs / Channels ({})",
                            self.player.state.editions.len()
                        ))
                        .strong()
                        .size(12.0)
                        .color(FEED_CYAN),
                    );
                    ui.add_space(4.0);

                    egui::ScrollArea::vertical()
                        .id_salt("editions_scroll")
                        .show(ui, |ui| {
                            for ed in &self.player.state.editions {
                                let label = ed.display_label();
                                if !query.is_empty() && !label.to_ascii_lowercase().contains(&query) {
                                    continue;
                                }
                                let is_active = self.player.state.current_edition == Some(ed.id);
                                let row_bg = if is_active {
                                    ACCENT_GLASS
                                } else {
                                    BG_ELEVATED
                                };
                                let border = if is_active { ACCENT_HOVER } else { BORDER_SUBTLE };

                                Frame::new()
                                    .fill(row_bg)
                                    .corner_radius(CornerRadius::same(6))
                                    .stroke(Stroke::new(1.0_f32, border))
                                    .inner_margin(Margin::symmetric(8, 6))
                                    .show(ui, |ui| {
                                        let text = if is_active {
                                            RichText::new(format!("▶ {label}"))
                                                .strong()
                                                .size(12.0)
                                                .color(TEXT_PRIMARY)
                                        } else {
                                            RichText::new(&label).size(12.0).color(TEXT_PRIMARY)
                                        };
                                        let resp = ui
                                            .add(
                                                egui::Label::new(text)
                                                    .wrap()
                                                    .sense(Sense::click()),
                                            );
                                        if resp.clicked() {
                                            select_edition = Some((ed.id, label.clone()));
                                        }
                                    });
                                ui.add_space(4.0);
                            }
                        });
                }

                // Section 3: Multi-Video Tracks (Multi-camera / multi-angle streams)
                let vtracks: Vec<_> = self
                    .player
                    .state
                    .video_tracks()
                    .into_iter()
                    .cloned()
                    .collect();
                if vtracks.len() > 1 {
                    rendered_any_section = true;
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!("Video Channels ({})", vtracks.len()))
                            .strong()
                            .size(12.0)
                            .color(ACCENT),
                    );
                    ui.add_space(4.0);
                    for tr in &vtracks {
                        let lbl = tr.display_label();
                        if !query.is_empty() && !lbl.to_ascii_lowercase().contains(&query) {
                            continue;
                        }
                        if ui.selectable_label(tr.selected, &lbl).clicked() {
                            select_vid = Some((Some(tr.id), lbl));
                        }
                    }
                }

                // Section 4: mpv-expanded network playlist entries
                if self.player.state.mpv_playlist.len() > 1 {
                    rendered_any_section = true;
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Expanded Feed Entries ({})",
                            self.player.state.mpv_playlist.len()
                        ))
                        .strong()
                        .size(12.0)
                        .color(FEED_CYAN),
                    );
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("mpv_pl_scroll")
                        .show(ui, |ui| {
                            for (idx, entry) in self.player.state.mpv_playlist.iter().enumerate() {
                                let lbl = entry.display_label(idx);
                                if !query.is_empty() && !lbl.to_ascii_lowercase().contains(&query) {
                                    continue;
                                }
                                let selected = self.player.state.mpv_playlist_pos == Some(idx);
                                if ui
                                    .selectable_label(selected, format!("{}. {lbl}", idx + 1))
                                    .on_hover_text(&entry.filename)
                                    .clicked()
                                {
                                    select_mpv_pl = Some((idx, lbl));
                                }
                            }
                        });
                }

                if !rendered_any_section {
                    ui.add_space(20.0);
                    ui.vertical_centered(|ui| {
                        if self.probing_feeds > 0 {
                            ui.spinner();
                            ui.label(RichText::new("Loading feed channels...").color(TEXT_MUTED));
                        } else {
                            ui.label(
                                RichText::new("No multi-channel feed active")
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(
                                    "Open an IPTV M3U/M3U8/PLS feed, multi-program MPEG-TS stream, or multi-variant HLS URL to browse and switch channels here.",
                                )
                                .size(11.5)
                                .color(TEXT_MUTED),
                            );
                        }
                    });
                }
            });

        if clear_failed_now {
            self.saved.failed_channels.clear();
            self.hide_failed_channels = false;
            self.saved.save();
            self.show_osd("Cleared failed channel marks");
        }
        if let Some(fav_url) = toggle_fav_url {
            let added = self.saved.toggle_favorite_channel(&fav_url);
            self.show_osd(if added {
                "Added to favorite channels"
            } else {
                "Removed from favorite channels"
            });
        }
        if let Some(idx) = switch_stream_idx {
            self.start_or_probe_item(ctx, idx, true);
        }
        if let Some((pl_idx, c_idx)) = select_feed_ch {
            self.select_feed_channel(pl_idx, c_idx);
        }
        if let Some((ed_id, lbl)) = select_edition {
            self.player.set_edition(ed_id);
            if let Ok(r) = self.renderer.lock() {
                r.mark_dirty();
            }
            self.show_osd(format!("Channel: {lbl}"));
        }
        if let Some((vid, lbl)) = select_vid {
            self.player.set_video_track(vid);
            if let Ok(r) = self.renderer.lock() {
                r.mark_dirty();
            }
            self.show_osd(format!("Video: {lbl}"));
        }
        if let Some((pos, lbl)) = select_mpv_pl {
            self.player.set_mpv_playlist_pos(pos);
            self.show_osd(format!("Channel: {lbl}"));
        }
    }

    fn show_playlist_panel(&mut self, ctx: &egui::Context) {
        if !self.show_playlist {
            return;
        }
        egui::SidePanel::right("playlist_panel")
            .default_width(295.0)
            .min_width(225.0)
            .max_width(440.0)
            .frame(
                Frame::new()
                    .fill(BG_PANEL)
                    .inner_margin(Margin::same(12))
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Streams & Playlist").strong().size(14.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Clear").clicked() {
                            self.playlist.clear();
                        }
                        if ui.small_button("+ Stream").clicked() {
                            self.show_stream_modal = true;
                            self.focus_stream_input = true;
                        }
                        if ui.small_button("+ File").clicked() {
                            self.open_file_dialog(ctx);
                        }
                    });
                });
                ui.separator();

                if self.playlist.items.is_empty() {
                    ui.add_space(24.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("Playlist is empty").color(TEXT_MUTED));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new("Drop files onto the window or add a network stream.")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });
                    return;
                }

                let mut play_clicked = None;
                let mut open_ch_for = None;
                let mut remove_clicked = None;

                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (idx, item) in self.playlist.items.iter().enumerate() {
                        let is_current = self.playlist.current == Some(idx);
                        let row_bg = if is_current {
                            ACCENT_GLASS
                        } else {
                            BG_ELEVATED
                        };
                        let border = if is_current { ACCENT_HOVER } else { BORDER_SUBTLE };

                        Frame::new()
                            .fill(row_bg)
                            .corner_radius(CornerRadius::same(10))
                            .stroke(Stroke::new(1.0_f32, border))
                            .inner_margin(Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    let badge_color = match item.kind {
                                        MediaKind::ChannelFeed => FEED_CYAN,
                                        MediaKind::Hls => FEED_CYAN,
                                        MediaKind::Rtsp => Color32::from_rgb(168, 85, 247),
                                        MediaKind::Rtmp => Color32::from_rgb(244, 114, 182),
                                        MediaKind::Http | MediaKind::Stream => {
                                            Color32::from_rgb(52, 211, 153)
                                        }
                                        MediaKind::LocalFile => TEXT_MUTED,
                                    };
                                    ui.label(
                                        RichText::new(item.kind.badge())
                                            .size(10.0)
                                            .strong()
                                            .color(badge_color),
                                    );

                                    let display = item.active_display_title();
                                    let title_text = if is_current {
                                        RichText::new(format!("▶ {display}"))
                                            .strong()
                                            .color(TEXT_PRIMARY)
                                    } else {
                                        RichText::new(display).color(TEXT_PRIMARY)
                                    };

                                    let resp = ui
                                        .add(
                                            egui::Label::new(title_text)
                                                .truncate()
                                                .sense(Sense::click()),
                                        )
                                        .on_hover_text(&item.uri);
                                    if resp.clicked() {
                                        play_clicked = Some(idx);
                                    }

                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.small_button("×").clicked() {
                                            remove_clicked = Some(idx);
                                        }
                                        if !item.channels.is_empty()
                                            && ui
                                                .small_button(format!("{} ch", item.channels.len()))
                                                .on_hover_text("Browse channels in this feed")
                                                .clicked()
                                        {
                                            open_ch_for = Some(idx);
                                        }
                                    });
                                });
                            });
                        ui.add_space(4.0);
                    }
                });

                if let Some(idx) = open_ch_for {
                    self.show_channels = true;
                    let needs_probe = self
                        .playlist
                        .items
                        .get(idx)
                        .is_some_and(|it| it.channels.is_empty());
                    if self.playlist.current != Some(idx) || needs_probe {
                        self.start_or_probe_item(ctx, idx, true);
                    }
                } else if let Some(idx) = play_clicked {
                    self.start_or_probe_item(ctx, idx, true);
                } else if let Some(idx) = remove_clicked {
                    self.playlist.remove(idx);
                }
            });
    }

    fn show_transport_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("transport_bar")
            .frame(
                Frame::new()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ctx, |ui| {
                Frame::new()
                    .fill(BG_GLASS_DOCK)
                    .corner_radius(CornerRadius::same(16))
                    .stroke(Stroke::new(1.0_f32, BORDER_SPECULAR))
                    .shadow(glass_shadow())
                    .inner_margin(Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        self.draw_seek_bar(ui);
                        ui.add_space(7.0);

                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;

                    if ui.button("⏮").on_hover_text("Previous item").clicked() {
                        self.play_prev();
                    }

                    if ui
                        .add_enabled(self.player.state.is_loaded, egui::Button::new("-1f"))
                        .on_hover_text("Step back 1 frame (,)")
                        .clicked()
                    {
                        self.player.frame_back_step();
                    }

                    let play_label = if !self.player.state.is_loaded
                        || self.player.state.paused
                        || self.player.state.eof_reached
                    {
                        " ▶ Play "
                    } else {
                        " ⏸ Pause "
                    };
                    if styled_button(ui, play_label, true)
                        .on_hover_text("Play / Pause (Space)")
                        .clicked()
                    {
                        if self.player.state.is_loaded {
                            self.player.toggle_pause();
                        } else if let Some(idx) = self.playlist.current.or(
                            if self.playlist.items.is_empty() {
                                None
                            } else {
                                Some(0)
                            },
                        ) {
                            self.play_playlist_index(idx);
                        } else {
                            self.open_file_dialog(ctx);
                        }
                    }

                    if ui
                        .add_enabled(self.player.state.is_loaded, egui::Button::new("⏹"))
                        .on_hover_text("Stop")
                        .clicked()
                    {
                        self.stop_playback();
                        self.show_osd("Stopped");
                    }

                    if ui
                        .add_enabled(self.player.state.is_loaded, egui::Button::new("+1f"))
                        .on_hover_text("Step forward 1 frame (.)")
                        .clicked()
                    {
                        self.player.frame_step();
                    }

                    if ui.button("⏭").on_hover_text("Next item").clicked() {
                        self.play_next(false);
                    }

                    ui.separator();

                    if self.player.state.is_live_stream() {
                        Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(255, 69, 58, 48))
                            .stroke(Stroke::new(1.0_f32, LIVE_RED))
                            .corner_radius(CornerRadius::same(99))
                            .inner_margin(Margin::symmetric(8, 2))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("● LIVE")
                                        .size(11.0)
                                        .strong()
                                        .color(Color32::WHITE),
                                );
                            });
                        ui.label(
                            RichText::new(format_time(self.player.state.time_pos))
                                .monospace()
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    } else {
                        let shown_pos = self
                            .scrubbing_time
                            .unwrap_or(self.player.state.time_pos);
                        ui.label(
                            RichText::new(format!(
                                "{} / {}",
                                format_time(shown_pos),
                                format_time(self.player.state.duration)
                            ))
                            .monospace()
                            .size(12.0)
                            .color(TEXT_PRIMARY),
                        );
                    }

                    let active_title = if let Some(item) = self.playlist.current_item() {
                        if !item.channels.is_empty() {
                            item.active_display_title()
                        } else if !self.player.state.media_title.is_empty() {
                            self.player.state.media_title.clone()
                        } else {
                            item.title.clone()
                        }
                    } else {
                        self.player.state.media_title.clone()
                    };
                    if !active_title.is_empty() {
                        ui.add_space(6.0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(active_title).color(TEXT_MUTED).size(12.0),
                            )
                            .truncate(),
                        );
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let mut vol = self.player.state.volume;
                        let vol_color = if vol > 100.0 {
                            Color32::from_rgb(250, 176, 5)
                        } else {
                            TEXT_PRIMARY
                        };
                        ui.label(
                            RichText::new(format!("{vol:>3.0}%"))
                                .monospace()
                                .size(11.5)
                                .color(vol_color),
                        );

                        let slider_resp = ui.add(
                            egui::Slider::new(&mut vol, 0.0..=150.0)
                                .show_value(false)
                                .trailing_fill(true),
                        );
                        if slider_resp.changed() {
                            self.player.set_volume(vol);
                            self.saved.volume = vol;
                        }
                        if slider_resp.drag_stopped() {
                            self.saved.save();
                        }

                        let mute_icon = if self.player.state.mute || self.player.state.volume < 0.5
                        {
                            "🔇"
                        } else if self.player.state.volume < 50.0 {
                            "🔉"
                        } else {
                            "🔊"
                        };
                        if ui
                            .button(mute_icon)
                            .on_hover_text("Mute / Unmute (M)")
                            .clicked()
                        {
                            self.player.toggle_mute();
                        }

                        ui.separator();

                        if styled_button(ui, "🔀", self.playlist.shuffle)
                            .on_hover_text("Toggle shuffle")
                            .clicked()
                        {
                            self.playlist.shuffle = !self.playlist.shuffle;
                            self.show_osd(if self.playlist.shuffle {
                                "Shuffle: On"
                            } else {
                                "Shuffle: Off"
                            });
                        }

                        let loop_icon = match self.playlist.loop_mode {
                            LoopMode::Off => "🔁",
                            LoopMode::RepeatAll => "🔁 All",
                            LoopMode::RepeatOne => "🔂 One",
                        };
                        if styled_button(
                            ui,
                            loop_icon,
                            self.playlist.loop_mode != LoopMode::Off,
                        )
                        .on_hover_text(self.playlist.loop_mode.label())
                        .clicked()
                        {
                            self.playlist.loop_mode = self.playlist.loop_mode.cycle();
                            self.show_osd(self.playlist.loop_mode.label());
                        }
                    });
                });
                    });
            });
    }

    fn draw_seek_bar(&mut self, ui: &mut egui::Ui) {
        let duration = self.player.state.duration;
        let seekable = self.player.state.is_loaded && duration > 0.1;

        let desired_size = Vec2::new(ui.available_width(), 18.0);
        let (rect, response) = ui.allocate_exact_size(
            desired_size,
            if seekable {
                Sense::click_and_drag()
            } else {
                Sense::hover()
            },
        );

        let bar_height = if response.hovered() || response.dragged() {
            7.0
        } else {
            5.0
        };
        let bar_rect = Rect::from_center_size(rect.center(), Vec2::new(rect.width(), bar_height));
        let painter = ui.painter();

        painter.rect_filled(
            bar_rect,
            CornerRadius::same(99),
            Color32::from_rgba_unmultiplied(255, 255, 255, 28),
        );

        if seekable {
            let current_time = self.scrubbing_time.unwrap_or(self.player.state.time_pos);
            let frac = (current_time / duration).clamp(0.0, 1.0) as f32;

            if self.player.state.cache_duration > 0.0 {
                let buffered_end =
                    ((self.player.state.time_pos + self.player.state.cache_duration) / duration)
                        .clamp(0.0, 1.0) as f32;
                let buf_rect = Rect::from_min_max(
                    bar_rect.min,
                    Pos2::new(
                        bar_rect.min.x + bar_rect.width() * buffered_end,
                        bar_rect.max.y,
                    ),
                );
                painter.rect_filled(buf_rect, CornerRadius::same(4), BUFFER_COLOR);
            }

            let fill_x = bar_rect.min.x + bar_rect.width() * frac;
            let fill_rect =
                Rect::from_min_max(bar_rect.min, Pos2::new(fill_x, bar_rect.max.y));
            painter.rect_filled(fill_rect, CornerRadius::same(4), ACCENT);

            let thumb_r = if response.hovered() || response.dragged() {
                7.0
            } else {
                5.0
            };
            painter.circle_filled(
                Pos2::new(fill_x, bar_rect.center().y),
                thumb_r,
                Color32::WHITE,
            );
            painter.circle_stroke(
                Pos2::new(fill_x, bar_rect.center().y),
                thumb_r,
                Stroke::new(1.5_f32, ACCENT),
            );

            if let Some(pointer) = response.interact_pointer_pos() {
                let t = ((pointer.x - bar_rect.min.x) / bar_rect.width()).clamp(0.0, 1.0) as f64;
                let target_sec = t * duration;

                if response.dragged() {
                    self.scrubbing_time = Some(target_sec);
                }
                if response.drag_stopped() || response.clicked() {
                    self.player.seek_absolute(target_sec);
                    self.scrubbing_time = None;
                }
            } else if !response.dragged() {
                self.scrubbing_time = None;
            }

            if let Some(hover_pos) = response.hover_pos() {
                let t = ((hover_pos.x - bar_rect.min.x) / bar_rect.width()).clamp(0.0, 1.0) as f64;
                let preview = format_time(t * duration);
                egui::show_tooltip_at(
                    ui.ctx(),
                    ui.layer_id(),
                    egui::Id::new("seek_preview_tip"),
                    Pos2::new(hover_pos.x - 24.0, bar_rect.min.y - 28.0),
                    |ui| {
                        ui.label(RichText::new(preview).monospace().size(11.5));
                    },
                );
            }
        } else if self.player.state.is_live_stream() {
            painter.rect_filled(bar_rect, CornerRadius::same(4), LIVE_RED);
        }
    }

    fn show_video_area(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG_CANVAS).inner_margin(Margin::ZERO))
            .show(ctx, |ui| {
                let rect = ui.available_rect_before_wrap();

                if self.player.state.is_loaded || self.player.state.is_loading {
                    let resp = ui.allocate_rect(rect, Sense::click());
                    if resp.double_clicked() {
                        self.toggle_fullscreen(ctx);
                    }
                    if resp.hovered() {
                        let scroll_y = ctx.input(|i| i.raw_scroll_delta.y);
                        if scroll_y.abs() > 4.0 {
                            let step = if scroll_y > 0.0 { 4.0 } else { -4.0 };
                            let v = (self.player.state.volume + step).clamp(0.0, 150.0);
                            self.player.set_volume(v);
                            self.saved.volume = v;
                            self.show_osd(format!("Volume: {:.0}%", v));
                        }
                    }

                    let renderer = Arc::clone(&self.renderer);
                    let egui_ctx = ctx.clone();
                    let callback = eframe::egui_glow::CallbackFn::new(move |info, painter| {
                        if let Ok(mut r) = renderer.lock() {
                            r.paint(painter.gl(), &info, &egui_ctx, painter.intermediate_fbo());
                        }
                    });
                    ui.painter().add(egui::PaintCallback {
                        rect,
                        callback: Arc::new(callback),
                    });
                } else {
                    self.draw_welcome_screen(ctx, ui, rect);
                }

                if self.player.state.is_loading || self.player.state.buffering || self.probing_feeds > 0 {
                    let badge_text = if self.probing_feeds > 0 {
                        "Loading feed channels...".to_string()
                    } else {
                        match self.player.state.cache_percent {
                            Some(pct) => format!("Buffering stream... {pct}%"),
                            None if self.player.state.is_loading => {
                                "Connecting / Loading media...".to_string()
                            }
                            None => "Buffering...".to_string(),
                        }
                    };
                    egui::Area::new(egui::Id::new("buffering_badge"))
                        .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 58.0))
                        .interactable(false)
                        .show(ctx, |ui| {
                            Frame::new()
                                .fill(BG_GLASS_DOCK)
                                .corner_radius(CornerRadius::same(99))
                                .stroke(Stroke::new(1.0_f32, BORDER_SPECULAR))
                                .shadow(glass_shadow())
                                .inner_margin(Margin::symmetric(16, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new(badge_text)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                                });
                        });
                }

                let gl_err = self
                    .renderer
                    .lock()
                    .ok()
                    .and_then(|r| r.init_error().map(str::to_string));
                let active_err = gl_err
                    .or_else(|| self.startup_error.clone())
                    .or_else(|| self.player.state.last_error.clone());

                if let Some(err_msg) = active_err {
                    egui::Area::new(egui::Id::new("error_banner"))
                        .fixed_pos(Pos2::new(rect.min.x + 18.0, rect.max.y - 72.0))
                        .show(ctx, |ui| {
                            Frame::new()
                                .fill(Color32::from_rgba_unmultiplied(68, 18, 24, 232))
                                .corner_radius(CornerRadius::same(14))
                                .stroke(Stroke::new(1.0_f32, LIVE_RED))
                                .shadow(glass_shadow())
                                .inner_margin(Margin::symmetric(14, 9))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!("⚠ {err_msg}"))
                                                .color(Color32::WHITE),
                                        );
                                        if let Some(idx) = self.playlist.current {
                                            if ui.small_button("Retry").clicked() {
                                                self.play_playlist_index(idx);
                                            }
                                            if self
                                                .playlist
                                                .items
                                                .get(idx)
                                                .is_some_and(|it| it.channels.len() > 1)
                                                && ui.small_button("Next Channel ⏭").clicked()
                                            {
                                                self.zap_channel(1);
                                            }
                                        }
                                        if ui.small_button("Dismiss").clicked() {
                                            self.player.state.last_error = None;
                                            self.startup_error = None;
                                        }
                                    });
                                });
                        });
                }

                if let Some(osd) = &self.osd {
                    if Instant::now() < osd.expires_at {
                        egui::Area::new(egui::Id::new("osd_toast"))
                            .anchor(egui::Align2::CENTER_TOP, Vec2::new(0.0, 58.0))
                            .interactable(false)
                            .show(ctx, |ui| {
                                Frame::new()
                                    .fill(BG_GLASS_DOCK)
                                    .corner_radius(CornerRadius::same(99))
                                    .stroke(Stroke::new(1.0_f32, BORDER_SPECULAR))
                                    .shadow(glass_shadow())
                                    .inner_margin(Margin::symmetric(16, 8))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(&osd.message)
                                                .strong()
                                                .size(13.5)
                                                .color(TEXT_PRIMARY),
                                        );
                                    });
                            });
                    }
                }

                let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
                if hovering_files {
                    let painter = ui.painter();
                    painter.rect_filled(
                        rect,
                        CornerRadius::ZERO,
                        Color32::from_rgba_unmultiplied(10, 132, 255, 28),
                    );
                    painter.rect_stroke(
                        rect.shrink(14.0),
                        CornerRadius::same(18),
                        Stroke::new(2.0_f32, ACCENT_HOVER),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Drop video, audio, M3U/PLS playlists, or subtitle files",
                        FontId::proportional(20.0),
                        Color32::WHITE,
                    );
                }
            });
    }

    fn draw_welcome_screen(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, rect: Rect) {
        let mut clicked_open_file = false;
        let mut clicked_open_stream = false;
        let mut quick_sample: Option<(&'static str, &'static str)> = None;

        // Smooth multi-ring ambient Apple Liquid Glass aurora glow (no hard circle edges).
        let painter = ui.painter();
        let center = rect.center();
        paint_soft_glow(
            painter,
            Pos2::new(center.x - 150.0, center.y - 60.0),
            270.0,
            10,
            132,
            255,
            20,
        );
        paint_soft_glow(
            painter,
            Pos2::new(center.x + 165.0, center.y + 55.0),
            250.0,
            100,
            210,
            255,
            14,
        );
        paint_soft_glow(
            painter,
            Pos2::new(center.x, center.y - 105.0),
            220.0,
            94,
            92,
            230,
            14,
        );

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect), |ui| {
            ui.vertical_centered(|ui| {
                let card_w = 590.0_f32.min(rect.width() - 48.0).max(340.0);
                let top_pad = ((rect.height() - 390.0) * 0.42).max(24.0);
                ui.add_space(top_pad);

                Frame::new()
                    .fill(BG_GLASS_DOCK)
                    .corner_radius(CornerRadius::same(22))
                    .stroke(Stroke::new(1.0_f32, BORDER_SPECULAR))
                    .shadow(glass_shadow())
                    .inner_margin(Margin::symmetric(28, 28))
                    .show(ui, |ui| {
                        ui.set_max_width(card_w);
                        ui.vertical_centered(|ui| {
                            ui.horizontal(|ui| {
                                let title_row_w = 278.0_f32.min(ui.available_width());
                                let pad = ((ui.available_width() - title_row_w) * 0.5).max(0.0);
                                ui.add_space(pad);
                                paint_subeplay_emblem(ui, 30.0);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("SubePlay")
                                        .size(31.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                            });
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Native Glass Media & IPTV Player  •  Powered by libmpv")
                                    .size(13.0)
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(22.0);

                            // Balanced 2x2 glass action grid
                            let pair_w = 368.0_f32.min(ui.available_width());
                            let pair_pad = ((ui.available_width() - pair_w) * 0.5).max(0.0);
                            ui.horizontal(|ui| {
                                ui.add_space(pair_pad);
                                if styled_large_button(ui, "🇯🇵  Japan Live TV", true).clicked() {
                                    quick_sample = Some((DEFAULT_STREAM_URL, DEFAULT_STREAM_TITLE));
                                }
                                ui.add_space(10.0);
                                if styled_large_button(ui, "🌍  Global Live TV", false).clicked() {
                                    quick_sample = Some((GLOBAL_STREAM_URL, GLOBAL_STREAM_TITLE));
                                }
                            });
                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.add_space(pair_pad);
                                if styled_large_button(ui, "🌐  Open Stream", false).clicked() {
                                    clicked_open_stream = true;
                                }
                                ui.add_space(10.0);
                                if styled_large_button(ui, "📂  Open Local File", false).clicked() {
                                    clicked_open_file = true;
                                }
                            });

                            ui.add_space(20.0);
                            ui.label(
                                RichText::new(
                                    "Multi-Channel IPTV (M3U/M3U8/PLS)  •  HLS & MPEG-DASH  •  RTSP / RTMP  •  Built-in VPN",
                                )
                                .size(11.5)
                                .color(TEXT_MUTED),
                            );
                            ui.label(
                                RichText::new(
                                    "Press ⌘K / Ctrl+K to Search  •  C for Channels  •  V for VPN & Locations  •  Drag & drop files anywhere",
                                )
                                .size(11.5)
                                .color(TEXT_MUTED),
                            );

                            ui.add_space(18.0);
                            ui.separator();
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("Quick Streams")
                                    .size(11.5)
                                    .strong()
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(6.0);

                            ui.horizontal_wrapped(|ui| {
                                for sample in SAMPLE_STREAMS {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(format!(
                                                    "[{}] {}",
                                                    sample.tag, sample.name
                                                ))
                                                .size(11.5)
                                                .color(TEXT_PRIMARY),
                                            )
                                            .fill(BG_ELEVATED)
                                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .corner_radius(CornerRadius::same(99)),
                                        )
                                        .clicked()
                                    {
                                        quick_sample = Some((sample.url, sample.name));
                                    }
                                }
                            });
                        });
                    });
            });
        });

        if clicked_open_file {
            self.open_file_dialog(ctx);
        }
        if clicked_open_stream {
            self.show_stream_modal = true;
            self.focus_stream_input = true;
        }
        if let Some((url, name)) = quick_sample {
            self.open_stream_url(ctx, url.to_string(), Some(name.to_string()), true);
        }
    }

    fn show_search_modal_window(&mut self, ctx: &egui::Context) {
        if !self.show_search_modal {
            return;
        }

        let mut open = self.show_search_modal;
        let mut trigger_yt = false;
        let mut load_all_feeds = false;
        let mut play_feed_hit: Option<(usize, usize)> = None;
        let mut play_yt_hit: Option<(String, String)> = None;

        let total_indexed_channels: usize = self.playlist.items.iter().map(|i| i.channels.len()).sum();
        let unloaded_feeds_count = self
            .playlist
            .items
            .iter()
            .filter(|i| i.channels.is_empty() && looks_like_playlist_feed(&i.uri))
            .count();

        egui::Window::new("🔍 Search Live TV & Streams")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(680.0)
            .default_height(520.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(glass_modal_frame())
            .show(ctx, |ui| {
                // 1. Search bar row
                let mut enter_pressed = false;
                ui.horizontal(|ui| {
                    let btn_w = 132.0;
                    let edit = ui.add_sized(
                        Vec2::new((ui.available_width() - btn_w - 8.0).max(180.0), 30.0),
                        egui::TextEdit::singleline(&mut self.search_query_input)
                            .hint_text("Search channels, football, news, anime, movies…")
                            .font(FontId::proportional(13.5)),
                    );
                    if self.focus_search_input {
                        edit.request_focus();
                        self.focus_search_input = false;
                    }
                    enter_pressed = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

                    let can_search = !self.search_query_input.trim().is_empty() && !self.search_yt_loading;
                    let btn_label = if self.search_yt_loading {
                        "Searching…"
                    } else {
                        "Search YouTube"
                    };
                    if ui
                        .add_enabled(
                            can_search,
                            egui::Button::new(
                                RichText::new(btn_label).strong().color(Color32::WHITE),
                            )
                            .fill(ACCENT)
                            .corner_radius(CornerRadius::same(8))
                            .min_size(Vec2::new(btn_w, 30.0)),
                        )
                        .clicked()
                    {
                        trigger_yt = true;
                    }
                });
                if enter_pressed && !self.search_query_input.trim().is_empty() {
                    trigger_yt = true;
                }

                ui.add_space(8.0);

                // 2. Source tabs + Live Only toggle + index status
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                    if styled_button(ui, "All", self.search_tab == SearchSourceTab::All).clicked() {
                        self.search_tab = SearchSourceTab::All;
                    }
                    if styled_button(
                        ui,
                        "📺 Live TV Feeds",
                        self.search_tab == SearchSourceTab::Feeds,
                    )
                    .clicked()
                    {
                        self.search_tab = SearchSourceTab::Feeds;
                    }
                    if styled_button(
                        ui,
                        "▶ YouTube",
                        self.search_tab == SearchSourceTab::YouTube,
                    )
                    .clicked()
                    {
                        self.search_tab = SearchSourceTab::YouTube;
                    }

                    ui.separator();

                    let live_label = if self.search_yt_live_only {
                        "● Live Only"
                    } else {
                        "All Videos"
                    };
                    if styled_button(ui, live_label, self.search_yt_live_only)
                        .on_hover_text(
                            "Live Only plays natively via HLS without yt-dlp. Non-live YouTube VODs may be blocked by YouTube.",
                        )
                        .clicked()
                    {
                        self.search_yt_live_only = !self.search_yt_live_only;
                        if !self.search_query_input.trim().is_empty() {
                            trigger_yt = true;
                        }
                    }

                    if unloaded_feeds_count > 0 {
                        let lbl = if self.probing_feeds > 0 {
                            format!("Indexing ({} left)…", self.probing_feeds)
                        } else {
                            format!("Load {unloaded_feeds_count} unloaded feed(s)")
                        };
                        if ui
                            .add_enabled(self.probing_feeds == 0, egui::Button::new(lbl))
                            .on_hover_text(
                                "Fetch all built-in & playlist feeds (Famelack Global, Global Live TV, etc.) so search covers every channel.",
                            )
                            .clicked()
                        {
                            load_all_feeds = true;
                        }
                    }
                });

                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!(
                        "{total_indexed_channels} channel(s) indexed across loaded feeds  •  Press Enter to also search public YouTube streams  •  Esc to close",
                    ))
                    .size(11.0)
                    .color(TEXT_MUTED),
                );
                ui.separator();

                let query = self.search_query_input.trim().to_string();
                let show_feeds = matches!(self.search_tab, SearchSourceTab::All | SearchSourceTab::Feeds);
                let show_yt = matches!(self.search_tab, SearchSourceTab::All | SearchSourceTab::YouTube);

                let feed_hits = if show_feeds && !query.is_empty() {
                    search_loaded_feeds(&self.playlist.items, &query, 60)
                } else {
                    Vec::new()
                };

                egui::ScrollArea::vertical()
                    .id_salt("global_search_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if query.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new("Try searching for:")
                                    .size(12.5)
                                    .strong()
                                    .color(TEXT_MUTED),
                            );
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| {
                                for chip in [
                                    "football",
                                    "soccer",
                                    "news",
                                    "japan",
                                    "sports",
                                    "movies",
                                    "anime",
                                    "weather",
                                    "music",
                                    "TBS",
                                ] {
                                    if ui.button(chip).clicked() {
                                        self.search_query_input = chip.to_string();
                                        trigger_yt = true;
                                    }
                                }
                            });
                            return;
                        }

                        // Section 1: Cross-Feed Live TV Channels
                        if show_feeds {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "📺 Live TV Feed Matches ({})",
                                        feed_hits.len()
                                    ))
                                    .strong()
                                    .size(12.5)
                                    .color(FEED_CYAN),
                                );
                            });
                            ui.add_space(4.0);

                            if feed_hits.is_empty() {
                                let hint = if unloaded_feeds_count > 0 {
                                    "No matches in currently loaded feeds — try clicking \"Load unloaded feed(s)\" above."
                                } else {
                                    "No matching channels found across your loaded feeds."
                                };
                                ui.label(RichText::new(hint).size(11.5).color(TEXT_MUTED));
                            } else {
                                for hit in &feed_hits {
                                    let is_working =
                                        self.working_channels.contains(&hit.channel.url);
                                    let failed =
                                        self.saved.failed_channels.contains_key(&hit.channel.url);
                                    Frame::new()
                                        .fill(if failed { VPN_RED_BG } else { BG_ELEVATED })
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(9))
                                        .inner_margin(Margin::symmetric(10, 6))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(hit.channel.flag()).size(14.0),
                                                );
                                                ui.vertical(|ui| {
                                                    let title_color = if is_working {
                                                        VPN_GREEN
                                                    } else {
                                                        TEXT_PRIMARY
                                                    };
                                                    ui.label(
                                                        RichText::new(&hit.channel.name)
                                                            .strong()
                                                            .size(12.5)
                                                            .color(title_color),
                                                    );
                                                    let sub = format!(
                                                        "{}  •  {}  •  {}",
                                                        hit.feed_title,
                                                        hit.channel.effective_country(),
                                                        hit.channel.group,
                                                    );
                                                    ui.label(
                                                        RichText::new(sub)
                                                            .size(10.5)
                                                            .color(TEXT_MUTED),
                                                    );
                                                });
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if styled_button(ui, "▶ Play", false)
                                                            .clicked()
                                                        {
                                                            play_feed_hit = Some((
                                                                hit.playlist_idx,
                                                                hit.channel_idx,
                                                            ));
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            }
                            ui.add_space(10.0);
                        }

                        // Section 2: Public YouTube Live & Stream Search
                        if show_yt {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "▶ YouTube {} ({})",
                                        if self.search_yt_live_only {
                                            "Live"
                                        } else {
                                            "Videos"
                                        },
                                        self.search_yt_results.len()
                                    ))
                                    .strong()
                                    .size(12.5)
                                    .color(LIVE_RED),
                                );
                                if self.search_yt_loading {
                                    ui.spinner();
                                }
                            });
                            ui.add_space(4.0);

                            if let Some(ref err) = self.search_yt_error {
                                ui.label(RichText::new(err).size(11.5).color(LIVE_RED));
                            } else if !self.search_yt_loading
                                && self.search_yt_results.is_empty()
                            {
                                let stale = self.search_yt_last_query != query
                                    || self.search_yt_last_live_only != self.search_yt_live_only;
                                let hint = if stale {
                                    "Press Enter or click \"Search YouTube\" to search public YouTube streams."
                                } else {
                                    "No YouTube results found for this query."
                                };
                                ui.label(RichText::new(hint).size(11.5).color(TEXT_MUTED));
                            } else {
                                for yt in &self.search_yt_results {
                                    Frame::new()
                                        .fill(BG_ELEVATED)
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .corner_radius(CornerRadius::same(9))
                                        .inner_margin(Margin::symmetric(10, 6))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                let badge_color = if yt.is_live {
                                                    LIVE_RED
                                                } else {
                                                    TEXT_MUTED
                                                };
                                                Frame::new()
                                                    .fill(if yt.is_live {
                                                        Color32::from_rgba_unmultiplied(255, 69, 58, 38)
                                                    } else {
                                                        BG_HOVER
                                                    })
                                                    .stroke(Stroke::new(1.0_f32, badge_color))
                                                    .corner_radius(CornerRadius::same(5))
                                                    .inner_margin(Margin::symmetric(5, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(&yt.duration_label)
                                                                .monospace()
                                                                .strong()
                                                                .size(10.0)
                                                                .color(if yt.is_live {
                                                                    Color32::WHITE
                                                                } else {
                                                                    TEXT_PRIMARY
                                                                }),
                                                        );
                                                    });

                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new(&yt.title)
                                                            .strong()
                                                            .size(12.5)
                                                            .color(TEXT_PRIMARY),
                                                    );
                                                    let mut parts = Vec::new();
                                                    if !yt.channel.is_empty() {
                                                        parts.push(yt.channel.as_str());
                                                    }
                                                    if !yt.meta.is_empty() {
                                                        parts.push(yt.meta.as_str());
                                                    }
                                                    if !parts.is_empty() {
                                                        ui.label(
                                                            RichText::new(parts.join("  •  "))
                                                                .size(10.5)
                                                                .color(TEXT_MUTED),
                                                        );
                                                    }
                                                });

                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if styled_button(ui, "▶ Play", false)
                                                            .clicked()
                                                        {
                                                            play_yt_hit = Some((
                                                                yt.url.clone(),
                                                                yt.title.clone(),
                                                            ));
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            }
                        }
                    });
            });

        self.show_search_modal = open;

        if load_all_feeds {
            self.load_all_unloaded_feeds(ctx);
        }
        if trigger_yt {
            self.trigger_youtube_search(ctx);
        }
        if let Some((pl_idx, ch_idx)) = play_feed_hit {
            self.show_search_modal = false;
            self.select_feed_channel(pl_idx, ch_idx);
        } else if let Some((url, title)) = play_yt_hit {
            self.show_search_modal = false;
            self.open_stream_url(ctx, url, Some(title), true);
        }
    }

    fn show_stream_modal_window(&mut self, ctx: &egui::Context) {
        if !self.show_stream_modal {
            return;
        }

        let mut open = self.show_stream_modal;
        let mut play_request: Option<(String, Option<String>, bool)> = None;
        let mut remove_recent_url: Option<String> = None;

        egui::Window::new("🌐 Open Network Stream / Multi-Channel Feed")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(560.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(glass_modal_frame())
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "Enter a stream or channel feed URL (M3U/PLS, Famelack, YouTube Live, HLS, MPEG-DASH, RTSP, RTMP):",
                    )
                    .size(12.5)
                    .color(TEXT_MUTED),
                );
                ui.add_space(8.0);

                let url_edit = ui.add_sized(
                    Vec2::new(ui.available_width(), 28.0),
                    egui::TextEdit::singleline(&mut self.stream_url_input)
                        .hint_text("https://famelack.com/tv/jp/...  or  https://example.com/channels.m3u")
                        .font(FontId::monospace(12.5)),
                );
                if self.focus_stream_input {
                    url_edit.request_focus();
                    self.focus_stream_input = false;
                }

                let enter_pressed =
                    url_edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Label (optional):").size(12.0).color(TEXT_MUTED));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.stream_title_input)
                            .hint_text("e.g., Live TV Feed / HDHomeRun / Security Cam")
                            .desired_width(ui.available_width()),
                    );
                });

                ui.add_space(10.0);

                egui::CollapsingHeader::new("Stream & Network Options")
                    .default_open(false)
                    .show(ui, |ui| {
                        let mut changed = false;

                        ui.horizontal(|ui| {
                            ui.label("Network Cache (sec):");
                            if ui
                                .add(
                                    egui::Slider::new(&mut self.saved.network.cache_secs, 2.0..=60.0)
                                        .suffix("s"),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        });

                        ui.horizontal(|ui| {
                            ui.label("RTSP Transport:");
                            egui::ComboBox::from_id_salt("rtsp_transport_combo")
                                .selected_text(self.saved.network.rtsp_transport.label())
                                .show_ui(ui, |ui| {
                                    for mode in [
                                        RtspTransport::Tcp,
                                        RtspTransport::Udp,
                                        RtspTransport::Http,
                                        RtspTransport::Auto,
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut self.saved.network.rtsp_transport,
                                                mode,
                                                mode.label(),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                        });

                        if ui
                            .checkbox(
                                &mut self.saved.network.ytdl_enabled,
                                "Enable yt-dlp URL extraction (YouTube, Twitch, etc.)",
                            )
                            .changed()
                        {
                            changed = true;
                        }

                        ui.horizontal(|ui| {
                            ui.label("User-Agent:");
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.saved.network.user_agent)
                                        .hint_text("Leave blank for default")
                                        .desired_width(ui.available_width()),
                                )
                                .changed()
                            {
                                changed = true;
                            }
                        });

                        if changed {
                            self.saved.save();
                        }
                    });

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let has_url = !self.stream_url_input.trim().is_empty();
                    if ui
                        .add_enabled(
                            has_url,
                            egui::Button::new(
                                RichText::new("▶ Play Stream").strong().color(Color32::WHITE),
                            )
                            .fill(ACCENT)
                            .corner_radius(CornerRadius::same(6)),
                        )
                        .clicked()
                        || (enter_pressed && has_url)
                    {
                        play_request = Some((
                            self.stream_url_input.clone(),
                            Some(self.stream_title_input.clone()),
                            true,
                        ));
                    }

                    if ui
                        .add_enabled(has_url, egui::Button::new("+ Add to Playlist"))
                        .clicked()
                    {
                        play_request = Some((
                            self.stream_url_input.clone(),
                            Some(self.stream_title_input.clone()),
                            false,
                        ));
                    }
                });

                ui.add_space(14.0);
                ui.separator();
                ui.label(RichText::new("Sample Public Streams").strong().size(12.5));
                ui.add_space(4.0);
                for sample in SAMPLE_STREAMS {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(sample.tag)
                                .size(10.5)
                                .strong()
                                .color(FEED_CYAN),
                        );
                        if ui.link(sample.name).on_hover_text(sample.url).clicked() {
                            play_request = Some((
                                sample.url.to_string(),
                                Some(sample.name.to_string()),
                                true,
                            ));
                        }
                    });
                }

                if !self.saved.recent_streams.is_empty() {
                    ui.add_space(12.0);
                    ui.separator();
                    ui.label(RichText::new("Recent Streams").strong().size(12.5));
                    ui.add_space(4.0);

                    egui::ScrollArea::vertical()
                        .max_height(130.0)
                        .show(ui, |ui| {
                            for recent in &self.saved.recent_streams {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(recent.kind.badge())
                                            .size(10.0)
                                            .strong()
                                            .color(ACCENT),
                                    );
                                    if ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(&recent.title).color(TEXT_PRIMARY),
                                            )
                                            .truncate()
                                            .sense(Sense::click()),
                                        )
                                        .on_hover_text(&recent.url)
                                        .clicked()
                                    {
                                        play_request = Some((
                                            recent.url.clone(),
                                            Some(recent.title.clone()),
                                            true,
                                        ));
                                    }
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if ui.small_button("×").clicked() {
                                            remove_recent_url = Some(recent.url.clone());
                                        }
                                    });
                                });
                            }
                        });
                }
            });

        self.show_stream_modal = open;

        if let Some(url) = remove_recent_url {
            self.saved.recent_streams.retain(|r| r.url != url);
            self.saved.save();
        }

        if let Some((url, title, play_now)) = play_request {
            self.open_stream_url(ctx, url, title, play_now);
            self.stream_url_input.clear();
            self.stream_title_input.clear();
            self.show_stream_modal = false;
        }
    }

    fn show_vpn_quick_picker_popover(&mut self, ctx: &egui::Context) {
        if !self.show_vpn_quick_picker {
            return;
        }

        let mut connect_region: Option<String> = None;
        let mut disconnect_now = false;
        let mut open_full_modal = false;
        let mut close_popover = false;
        let mut refresh_now = false;

        egui::Window::new("vpn_quick_picker")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .fixed_size(Vec2::new(380.0, 0.0))
            .anchor(egui::Align2::RIGHT_TOP, Vec2::new(-14.0, 52.0))
            .frame(
                Frame::new()
                    .fill(BG_GLASS_DOCK)
                    .stroke(Stroke::new(1.0_f32, BORDER_SPECULAR))
                    .shadow(glass_shadow())
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("🌍 Quick VPN Location")
                            .strong()
                            .size(13.5)
                            .color(TEXT_PRIMARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("×").on_hover_text("Close (Esc)").clicked() {
                            close_popover = true;
                        }
                        if ui
                            .add_enabled(!self.vpn.express_loading, egui::Button::new("↻").small())
                            .on_hover_text("Refresh ExpressVPN locations & status")
                            .clicked()
                        {
                            refresh_now = true;
                        }
                    });
                });

                ui.add_space(6.0);

                // Active tunnel status bar
                match &self.vpn.status {
                    VpnStatus::Connected {
                        display_name,
                        external_ip,
                        ..
                    } => {
                        Frame::new()
                            .fill(VPN_GREEN_BG)
                            .stroke(Stroke::new(1.0_f32, VPN_GREEN))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(format!("● {display_name}"))
                                                .strong()
                                                .size(12.0)
                                                .color(VPN_GREEN),
                                        );
                                        if let Some(ip) = external_ip {
                                            ui.label(
                                                RichText::new(format!("IP: {ip}"))
                                                    .size(11.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        }
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if styled_button(ui, "Disconnect", false).clicked() {
                                            disconnect_now = true;
                                        }
                                    });
                                });
                            });
                        ui.add_space(8.0);
                    }
                    VpnStatus::Connecting { display_name, .. } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(format!("Connecting to {display_name}…"))
                                    .size(12.0)
                                    .color(ACCENT),
                            );
                        });
                        ui.add_space(6.0);
                    }
                    VpnStatus::Disconnecting { display_name } => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(format!("Disconnecting {display_name}…"))
                                    .size(12.0)
                                    .color(ACCENT),
                            );
                        });
                        ui.add_space(6.0);
                    }
                    VpnStatus::Error { message, .. } => {
                        ui.label(RichText::new(message).size(11.5).color(LIVE_RED));
                        ui.add_space(6.0);
                    }
                    VpnStatus::Disconnected => {}
                }

                // Cascading Country -> State/Province -> City selector
                if let Some(rid) =
                    self.render_cascading_location_picker(ui, "topbar_vpn_picker", true)
                {
                    connect_region = Some(rid);
                }

                // Instant search across countries, states & cities
                if !self.vpn.express_regions.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.vpn_location_search)
                                .hint_text("Search country, state, or city…")
                                .desired_width(ui.available_width() - 26.0),
                        );
                        if !self.vpn_location_search.is_empty() && ui.small_button("×").clicked() {
                            self.vpn_location_search.clear();
                        }
                    });

                    let q = self.vpn_location_search.trim().to_lowercase();
                    if !q.is_empty() {
                        ui.add_space(4.0);
                        let active_id = self.vpn.active_express_region_id().map(str::to_string);
                        let matches: Vec<VpnRegion> = self
                            .vpn
                            .express_regions
                            .iter()
                            .filter(|r| r.matches_query(&q))
                            .take(10)
                            .cloned()
                            .collect();
                        if matches.is_empty() {
                            ui.label(
                                RichText::new("No matching locations.")
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                            );
                        } else {
                            egui::ScrollArea::vertical().max_height(175.0).show(ui, |ui| {
                                for r in matches {
                                    let is_active = active_id.as_deref() == Some(r.id.as_str());
                                    ui.horizontal(|ui| {
                                        let lbl =
                                            format!("{} {}", r.flag(), r.display_location());
                                        if ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(lbl).size(12.0).color(
                                                        if is_active {
                                                            VPN_GREEN
                                                        } else {
                                                            TEXT_PRIMARY
                                                        },
                                                    ),
                                                )
                                                .truncate()
                                                .sense(Sense::click()),
                                            )
                                            .clicked()
                                        {
                                            connect_region = Some(r.id.clone());
                                        }
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if styled_button(
                                                    ui,
                                                    if is_active { "Active" } else { "Go" },
                                                    !is_active,
                                                )
                                                .clicked()
                                                {
                                                    connect_region = Some(r.id.clone());
                                                }
                                            },
                                        );
                                    });
                                }
                            });
                        }
                    } else {
                        // Favorites & Recent quick chips
                        let favs = self.saved.vpn.favorite_regions.clone();
                        let recents = self.saved.vpn.recent_regions.clone();
                        if !favs.is_empty() {
                            ui.add_space(6.0);
                            ui.label(RichText::new("★ Favorites").size(11.0).color(TEXT_MUTED));
                            ui.horizontal_wrapped(|ui| {
                                for rid in favs.iter().take(6) {
                                    let reg = self
                                        .vpn
                                        .find_region(rid)
                                        .cloned()
                                        .unwrap_or_else(|| expressvpn::parse_expressvpn_region(rid));
                                    let chip = format!("{} {}", reg.flag(), reg.compact_label());
                                    let is_act =
                                        self.vpn.active_express_region_id() == Some(rid.as_str());
                                    if styled_button(ui, &chip, is_act).clicked() {
                                        connect_region = Some(rid.clone());
                                    }
                                }
                            });
                        }
                        if !recents.is_empty() {
                            ui.add_space(4.0);
                            ui.label(RichText::new("Recent").size(11.0).color(TEXT_MUTED));
                            ui.horizontal_wrapped(|ui| {
                                for rid in recents.iter().take(4) {
                                    let reg = self
                                        .vpn
                                        .find_region(rid)
                                        .cloned()
                                        .unwrap_or_else(|| expressvpn::parse_expressvpn_region(rid));
                                    let chip = format!("{} {}", reg.flag(), reg.compact_label());
                                    let is_act =
                                        self.vpn.active_express_region_id() == Some(rid.as_str());
                                    if styled_button(ui, &chip, is_act).clicked() {
                                        connect_region = Some(rid.clone());
                                    }
                                }
                            });
                        }
                    }
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.link("⚙ Full VPN Settings & Custom Profiles…").clicked() {
                        open_full_modal = true;
                    }
                });
            });

        if close_popover {
            self.show_vpn_quick_picker = false;
        }
        if refresh_now {
            self.vpn.refresh_expressvpn(ctx.clone());
        }
        if disconnect_now {
            self.disconnect_vpn(ctx);
        }
        if let Some(rid) = connect_region {
            self.show_vpn_quick_picker = false;
            self.connect_express_region(ctx, rid);
        }
        if open_full_modal {
            self.show_vpn_quick_picker = false;
            self.show_vpn_modal = true;
        }
    }

    fn show_vpn_modal_window(&mut self, ctx: &egui::Context) {
        if !self.show_vpn_modal {
            return;
        }

        let mut open = self.show_vpn_modal;
        let mut connect_profile: Option<VpnProfile> = None;
        let mut connect_express_region_id: Option<String> = None;
        let mut disconnect_now = false;
        let mut recheck_ip = false;
        let mut refresh_express = false;
        let mut set_protocol_req: Option<String> = None;
        let mut delete_profile_id: Option<String> = None;
        let mut import_wg_dialog = false;

        egui::Window::new("🛡 SubePlay VPN")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(610.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .frame(glass_modal_frame())
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().max_height(610.0).show(ui, |ui| {
                    // 1. Live VPN status card
                    let (rx_bytes, tx_bytes) = self.vpn.traffic_bytes();
                    Frame::new()
                        .fill(BG_ELEVATED)
                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| match &self.vpn.status {
                            VpnStatus::Connected {
                                backend,
                                display_name,
                                external_ip,
                                external_location,
                                checking_ip,
                                ..
                            } => {
                                ui.horizontal(|ui| {
                                    let provider_tag = match backend {
                                        VpnBackend::ExpressVpn { .. } => "ExpressVPN",
                                        VpnBackend::LocalProxy { .. } => "Local Tunnel",
                                    };
                                    ui.label(
                                        RichText::new(format!(
                                            "● Connected ({provider_tag}) — {display_name}"
                                        ))
                                        .strong()
                                        .color(VPN_GREEN)
                                        .size(13.5),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if styled_button(ui, "Disconnect", false).clicked() {
                                            disconnect_now = true;
                                        }
                                        if ui
                                            .add_enabled(
                                                !*checking_ip,
                                                egui::Button::new(
                                                    RichText::new(if *checking_ip {
                                                        "Checking IP…"
                                                    } else {
                                                        "Check IP"
                                                    })
                                                    .size(12.0),
                                                ),
                                            )
                                            .clicked()
                                        {
                                            recheck_ip = true;
                                        }
                                    });
                                });
                                ui.add_space(4.0);
                                let ip_line = match (external_ip, external_location, *checking_ip) {
                                    (Some(ip), Some(loc), _) => {
                                        format!("External IP: {ip}  ({loc})")
                                    }
                                    (Some(ip), None, _) => format!("External IP: {ip}"),
                                    (None, _, true) => {
                                        "External IP: verifying through tunnel…".to_string()
                                    }
                                    (None, _, false) => {
                                        "External IP: unavailable (click Check IP to retry)"
                                            .to_string()
                                    }
                                };
                                ui.label(RichText::new(ip_line).size(12.5).color(TEXT_PRIMARY));
                                match backend {
                                    VpnBackend::ExpressVpn {
                                        region_id,
                                        protocol,
                                    } => {
                                        ui.label(
                                            RichText::new(format!(
                                                "Region ID: {region_id}   •   Protocol: {}   •   System tunnel active for SubePlay",
                                                expressvpn::protocol_label(protocol)
                                            ))
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                    VpnBackend::LocalProxy { display_addr, .. } => {
                                        ui.label(
                                            RichText::new(format!(
                                                "Local bridge: {display_addr} (authenticated)   •   ↓ {}   ↑ {}",
                                                format_bytes(rx_bytes),
                                                format_bytes(tx_bytes)
                                            ))
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                        );
                                    }
                                }
                            }
                            VpnStatus::Connecting { display_name, .. } => {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new(format!("Connecting to {display_name}…"))
                                            .strong()
                                            .color(ACCENT),
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if styled_button(ui, "Cancel", false).clicked() {
                                            disconnect_now = true;
                                        }
                                    });
                                });
                            }
                            VpnStatus::Disconnecting { display_name } => {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new(format!("Disconnecting {display_name}…"))
                                            .strong()
                                            .color(ACCENT),
                                    );
                                });
                            }
                            VpnStatus::Error {
                                display_name,
                                message,
                            } => {
                                ui.label(
                                    RichText::new(format!("Connection failed — {display_name}"))
                                        .strong()
                                        .color(LIVE_RED),
                                );
                                ui.label(RichText::new(message).size(12.0).color(TEXT_MUTED));
                            }
                            VpnStatus::Disconnected => {
                                ui.label(
                                    RichText::new("● Disconnected")
                                        .strong()
                                        .color(TEXT_MUTED)
                                        .size(13.5),
                                );
                                ui.label(
                                    RichText::new(
                                        "Pick any ExpressVPN Country / State / City below, or use a custom WireGuard / SOCKS5 / HTTP tunnel.",
                                    )
                                    .size(11.5)
                                    .color(TEXT_MUTED),
                                );
                            }
                        });

                    ui.add_space(8.0);
                    let ks_changed = ui
                        .checkbox(
                            &mut self.saved.vpn.kill_switch,
                            RichText::new(
                                "Kill Switch — block all network streams & feeds unless VPN is connected",
                            )
                            .size(12.5),
                        )
                        .changed();
                    if ks_changed {
                        self.saved.save();
                        self.stop_if_kill_switch_active(
                            "Kill Switch enabled — stopped unprotected stream",
                        );
                    }

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        let exp_label = if self.vpn.express_regions.is_empty() {
                            "🌍 ExpressVPN Locations".to_string()
                        } else {
                            format!(
                                "🌍 ExpressVPN Locations ({})",
                                self.vpn.express_regions.len()
                            )
                        };
                        if styled_button(
                            ui,
                            &exp_label,
                            self.vpn_modal_tab == VpnModalTab::ExpressVpn,
                        )
                        .clicked()
                        {
                            self.vpn_modal_tab = VpnModalTab::ExpressVpn;
                            if self.vpn.express_regions.is_empty() && !self.vpn.express_loading {
                                refresh_express = true;
                            }
                        }
                        let custom_label = format!(
                            "🔧 Custom WireGuard / Proxy ({})",
                            self.saved.vpn.profiles.len()
                        );
                        if styled_button(
                            ui,
                            &custom_label,
                            self.vpn_modal_tab == VpnModalTab::CustomProfiles,
                        )
                        .clicked()
                        {
                            self.vpn_modal_tab = VpnModalTab::CustomProfiles;
                        }
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);

                    match self.vpn_modal_tab {
                        VpnModalTab::ExpressVpn => {
                            // Top row: Protocol selector + Refresh button
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Select Country, State & City")
                                        .strong()
                                        .size(13.0)
                                        .color(TEXT_PRIMARY),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add_enabled(
                                            !self.vpn.express_loading,
                                            egui::Button::new("↻ Refresh").small(),
                                        )
                                        .clicked()
                                    {
                                        refresh_express = true;
                                    }
                                    if self.vpn.has_expressvpn() {
                                        let mut chosen_proto = self.vpn.express_protocol.clone();
                                        egui::ComboBox::from_id_salt("express_proto_combo")
                                            .width(125.0)
                                            .selected_text(expressvpn::protocol_label(
                                                &chosen_proto,
                                            ))
                                            .show_ui(ui, |ui| {
                                                for (id, label) in EXPRESS_PROTOCOLS {
                                                    if ui
                                                        .selectable_value(
                                                            &mut chosen_proto,
                                                            (*id).to_string(),
                                                            *label,
                                                        )
                                                        .changed()
                                                    {
                                                        set_protocol_req =
                                                            Some((*id).to_string());
                                                    }
                                                }
                                            });
                                        ui.label(
                                            RichText::new("Protocol:")
                                                .size(11.5)
                                                .color(TEXT_MUTED),
                                        );
                                    }
                                });
                            });

                            ui.add_space(6.0);

                            // Cascading Country -> State/Province -> City selector card
                            Frame::new()
                                .fill(BG_ELEVATED)
                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::same(10))
                                .show(ui, |ui| {
                                    if let Some(rid) = self.render_cascading_location_picker(
                                        ui,
                                        "modal_vpn_picker",
                                        false,
                                    ) {
                                        connect_express_region_id = Some(rid);
                                    }
                                });

                            // Favorites & Recent Locations quick bar
                            let favs = self.saved.vpn.favorite_regions.clone();
                            let recents = self.saved.vpn.recent_regions.clone();
                            if !favs.is_empty() {
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("★ Pinned Locations")
                                        .strong()
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    for rid in &favs {
                                        let reg = self
                                            .vpn
                                            .find_region(rid)
                                            .cloned()
                                            .unwrap_or_else(|| {
                                                expressvpn::parse_expressvpn_region(rid)
                                            });
                                        let chip =
                                            format!("{} {}", reg.flag(), reg.compact_label());
                                        let is_act = self.vpn.active_express_region_id()
                                            == Some(rid.as_str());
                                        if styled_button(ui, &chip, is_act)
                                            .on_hover_text(reg.display_location())
                                            .clicked()
                                        {
                                            connect_express_region_id = Some(rid.clone());
                                        }
                                    }
                                });
                            }
                            if !recents.is_empty() {
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new("Recent Locations")
                                        .strong()
                                        .size(12.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(2.0);
                                ui.horizontal_wrapped(|ui| {
                                    for rid in recents.iter().take(6) {
                                        let reg = self
                                            .vpn
                                            .find_region(rid)
                                            .cloned()
                                            .unwrap_or_else(|| {
                                                expressvpn::parse_expressvpn_region(rid)
                                            });
                                        let chip =
                                            format!("{} {}", reg.flag(), reg.compact_label());
                                        let is_act = self.vpn.active_express_region_id()
                                            == Some(rid.as_str());
                                        if styled_button(ui, &chip, is_act)
                                            .on_hover_text(reg.display_location())
                                            .clicked()
                                        {
                                            connect_express_region_id = Some(rid.clone());
                                        }
                                    }
                                });
                            }

                            // Full searchable directory of all ExpressVPN locations
                            if !self.vpn.express_regions.is_empty() {
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("Search All Locations:")
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.vpn_location_search)
                                            .hint_text(
                                                "e.g. California, Texas, New York, Tokyo, London, Germany…",
                                            )
                                            .desired_width(ui.available_width() - 28.0),
                                    );
                                    if !self.vpn_location_search.is_empty()
                                        && ui.small_button("×").clicked()
                                    {
                                        self.vpn_location_search.clear();
                                    }
                                });

                                ui.add_space(6.0);
                                let q = self.vpn_location_search.trim().to_lowercase();
                                let active_id =
                                    self.vpn.active_express_region_id().map(str::to_string);
                                let filtered: Vec<VpnRegion> = self
                                    .vpn
                                    .express_regions
                                    .iter()
                                    .filter(|r| {
                                        if q.is_empty() {
                                            r.country == self.vpn_selected_country
                                                && (self.vpn_selected_state.is_empty()
                                                    || r.state.as_deref()
                                                        == Some(self.vpn_selected_state.as_str()))
                                        } else {
                                            r.matches_query(&q)
                                        }
                                    })
                                    .cloned()
                                    .collect();

                                let heading = if q.is_empty() {
                                    if self.vpn_selected_state.is_empty() {
                                        format!(
                                            "{} — {} location(s)",
                                            self.vpn_selected_country,
                                            filtered.len()
                                        )
                                    } else {
                                        format!(
                                            "{} › {} — {} location(s)",
                                            self.vpn_selected_country,
                                            self.vpn_selected_state,
                                            filtered.len()
                                        )
                                    }
                                } else {
                                    format!("Search matches ({})", filtered.len())
                                };
                                ui.label(RichText::new(heading).size(11.5).color(TEXT_MUTED));
                                ui.add_space(4.0);

                                egui::ScrollArea::vertical()
                                    .id_salt("express_regions_list")
                                    .max_height(210.0)
                                    .show(ui, |ui| {
                                        if filtered.is_empty() {
                                            ui.label(
                                                RichText::new("No locations match your search.")
                                                    .size(12.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        }
                                        for reg in filtered {
                                            let is_active =
                                                active_id.as_deref() == Some(reg.id.as_str());
                                            let is_fav =
                                                self.saved.vpn.is_favorite_region(&reg.id);
                                            Frame::new()
                                                .fill(if is_active {
                                                    VPN_GREEN_BG
                                                } else {
                                                    BG_ELEVATED
                                                })
                                                .stroke(Stroke::new(
                                                    1.0_f32,
                                                    if is_active {
                                                        VPN_GREEN
                                                    } else {
                                                        BORDER_SUBTLE
                                                    },
                                                ))
                                                .corner_radius(CornerRadius::same(6))
                                                .inner_margin(Margin::symmetric(10, 6))
                                                .show(ui, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(reg.flag()).size(14.0),
                                                        );
                                                        ui.vertical(|ui| {
                                                            let title = match &reg.state {
                                                                Some(st)
                                                                    if !reg
                                                                        .city
                                                                        .eq_ignore_ascii_case(st)
                                                                        && !reg
                                                                            .city
                                                                            .starts_with(st) =>
                                                                {
                                                                    format!("{}, {st}", reg.city)
                                                                }
                                                                _ => reg.city.clone(),
                                                            };
                                                            ui.label(
                                                                RichText::new(title)
                                                                    .strong()
                                                                    .size(12.5)
                                                                    .color(if is_active {
                                                                        VPN_GREEN
                                                                    } else {
                                                                        TEXT_PRIMARY
                                                                    }),
                                                            );
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "{}  •  {}",
                                                                    reg.country, reg.id
                                                                ))
                                                                .size(10.5)
                                                                .color(TEXT_MUTED),
                                                            );
                                                        });
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                if is_active
                                                                    && self.vpn.is_connected()
                                                                {
                                                                    if styled_button(
                                                                        ui,
                                                                        "Disconnect",
                                                                        false,
                                                                    )
                                                                    .clicked()
                                                                    {
                                                                        disconnect_now = true;
                                                                    }
                                                                } else if styled_button(
                                                                    ui,
                                                                    "Connect",
                                                                    true,
                                                                )
                                                                .clicked()
                                                                {
                                                                    connect_express_region_id =
                                                                        Some(reg.id.clone());
                                                                }

                                                                if ui
                                                                    .button(
                                                                        RichText::new(if is_fav {
                                                                            "★"
                                                                        } else {
                                                                            "☆"
                                                                        })
                                                                        .color(if is_fav {
                                                                            ACCENT
                                                                        } else {
                                                                            TEXT_MUTED
                                                                        }),
                                                                    )
                                                                    .on_hover_text(if is_fav {
                                                                        "Remove favorite"
                                                                    } else {
                                                                        "Pin favorite"
                                                                    })
                                                                    .clicked()
                                                                {
                                                                    self.saved
                                                                        .vpn
                                                                        .toggle_favorite_region(
                                                                            &reg.id,
                                                                        );
                                                                    self.saved.save();
                                                                }
                                                            },
                                                        );
                                                    });
                                                });
                                            ui.add_space(3.0);
                                        }
                                    });
                            }
                        }

                        VpnModalTab::CustomProfiles => {
                            // 2. Saved Custom Profiles
                            ui.label(
                                RichText::new(format!(
                                    "Saved Custom Profiles ({})",
                                    self.saved.vpn.profiles.len()
                                ))
                                .strong()
                                .size(13.0)
                                .color(TEXT_PRIMARY),
                            );
                            ui.add_space(4.0);

                            if self.saved.vpn.profiles.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "No custom profiles yet. Import a WireGuard .conf file or add a SOCKS5 / HTTP proxy below.",
                                    )
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                                );
                            } else {
                                let active_id =
                                    self.vpn.active_profile_id().map(str::to_string);
                                let is_connecting =
                                    matches!(self.vpn.status, VpnStatus::Connecting { .. });
                                let profiles_snapshot = self.saved.vpn.profiles.clone();
                                for prof in profiles_snapshot {
                                    let is_active =
                                        active_id.as_deref() == Some(prof.id.as_str());
                                    Frame::new()
                                        .fill(if is_active {
                                            VPN_GREEN_BG
                                        } else {
                                            BG_ELEVATED
                                        })
                                        .stroke(Stroke::new(
                                            1.0_f32,
                                            if is_active { VPN_GREEN } else { BORDER_SUBTLE },
                                        ))
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(10, 7))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!("[{}]", prof.badge()))
                                                        .strong()
                                                        .size(11.0)
                                                        .color(FEED_CYAN),
                                                );
                                                ui.vertical(|ui| {
                                                    let title = match prof.location_label() {
                                                        Some(loc) => {
                                                            format!("{}  •  {loc}", prof.name)
                                                        }
                                                        None => prof.name.clone(),
                                                    };
                                                    ui.label(
                                                        RichText::new(title)
                                                            .strong()
                                                            .size(12.5)
                                                            .color(TEXT_PRIMARY),
                                                    );
                                                    ui.label(
                                                        RichText::new(prof.endpoint_summary())
                                                            .size(11.0)
                                                            .color(TEXT_MUTED),
                                                    );
                                                });
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::Center),
                                                    |ui| {
                                                        if ui
                                                            .button(
                                                                RichText::new("✕")
                                                                    .size(12.0)
                                                                    .color(TEXT_MUTED),
                                                            )
                                                            .on_hover_text("Delete profile")
                                                            .clicked()
                                                        {
                                                            delete_profile_id =
                                                                Some(prof.id.clone());
                                                        }
                                                        if is_active {
                                                            if styled_button(
                                                                ui,
                                                                if is_connecting {
                                                                    "Cancel"
                                                                } else {
                                                                    "Disconnect"
                                                                },
                                                                false,
                                                            )
                                                            .clicked()
                                                            {
                                                                disconnect_now = true;
                                                            }
                                                        } else if styled_button(
                                                            ui, "Connect", true,
                                                        )
                                                        .clicked()
                                                        {
                                                            connect_profile = Some(prof.clone());
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            }

                            ui.add_space(8.0);
                            ui.separator();
                            ui.add_space(6.0);

                            // 3. Add Custom Profile Form
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Add Profile:")
                                        .strong()
                                        .size(13.0)
                                        .color(TEXT_PRIMARY),
                                );
                                if styled_button(
                                    ui,
                                    "WireGuard (.conf)",
                                    self.vpn_add_tab == VpnAddTab::WireGuard,
                                )
                                .clicked()
                                {
                                    self.vpn_add_tab = VpnAddTab::WireGuard;
                                    self.vpn_form_error = None;
                                }
                                if styled_button(
                                    ui,
                                    "SOCKS5",
                                    self.vpn_add_tab == VpnAddTab::Socks5,
                                )
                                .clicked()
                                {
                                    self.vpn_add_tab = VpnAddTab::Socks5;
                                    if self.vpn_port_input.is_empty()
                                        || self.vpn_port_input == "8080"
                                    {
                                        self.vpn_port_input = "1080".to_string();
                                    }
                                    self.vpn_form_error = None;
                                }
                                if styled_button(
                                    ui,
                                    "HTTP Proxy",
                                    self.vpn_add_tab == VpnAddTab::Http,
                                )
                                .clicked()
                                {
                                    self.vpn_add_tab = VpnAddTab::Http;
                                    if self.vpn_port_input.is_empty()
                                        || self.vpn_port_input == "1080"
                                    {
                                        self.vpn_port_input = "8080".to_string();
                                    }
                                    self.vpn_form_error = None;
                                }
                            });

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Profile Name:").size(12.0).color(TEXT_MUTED),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.vpn_name_input)
                                        .hint_text("e.g. Home WireGuard")
                                        .desired_width(250.0),
                                );
                                if self.vpn_add_tab == VpnAddTab::WireGuard
                                    && styled_button(ui, "Import .conf…", false).clicked()
                                {
                                    import_wg_dialog = true;
                                }
                            });

                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Country:").size(11.5).color(TEXT_MUTED));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.vpn_country_input)
                                        .hint_text("United States")
                                        .desired_width(120.0),
                                );
                                ui.label(RichText::new("State:").size(11.5).color(TEXT_MUTED));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.vpn_state_input)
                                        .hint_text("California")
                                        .desired_width(110.0),
                                );
                                ui.label(RichText::new("City:").size(11.5).color(TEXT_MUTED));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.vpn_city_input)
                                        .hint_text("Los Angeles")
                                        .desired_width(115.0),
                                );
                            });

                            ui.add_space(6.0);
                            match self.vpn_add_tab {
                                VpnAddTab::WireGuard => {
                                    ui.label(
                                        RichText::new(
                                            "Paste WireGuard configuration ([Interface] & [Peer]):",
                                        )
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    );
                                    ui.add(
                                        egui::TextEdit::multiline(&mut self.vpn_wg_text_input)
                                            .code_editor()
                                            .desired_rows(5)
                                            .desired_width(f32::INFINITY)
                                            .hint_text(
                                                "[Interface]\nPrivateKey = ...\nAddress = 10.x.x.x/32\n\n[Peer]\nPublicKey = ...\nEndpoint = host:51820",
                                            ),
                                    );
                                }
                                VpnAddTab::Socks5 | VpnAddTab::Http => {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Host:").size(12.0).color(TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.vpn_host_input)
                                                .hint_text("proxy.example.com")
                                                .desired_width(250.0),
                                        );
                                        ui.label(
                                            RichText::new("Port:").size(12.0).color(TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.vpn_port_input)
                                                .desired_width(70.0),
                                        );
                                    });
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new("Username (opt):")
                                                .size(12.0)
                                                .color(TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.vpn_user_input)
                                                .desired_width(145.0),
                                        );
                                        ui.label(
                                            RichText::new("Password (opt):")
                                                .size(12.0)
                                                .color(TEXT_MUTED),
                                        );
                                        ui.add(
                                            egui::TextEdit::singleline(&mut self.vpn_pass_input)
                                                .password(true)
                                                .desired_width(145.0),
                                        );
                                    });
                                }
                            }

                            if let Some(err) = &self.vpn_form_error {
                                ui.add_space(4.0);
                                ui.label(RichText::new(err).size(12.0).color(LIVE_RED));
                            }

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                let save_only =
                                    styled_button(ui, "Add Profile", false).clicked();
                                let save_and_connect =
                                    styled_button(ui, "Save & Connect", true).clicked();
                                if save_only || save_and_connect {
                                    let country = Some(self.vpn_country_input.clone());
                                    let state = Some(self.vpn_state_input.clone());
                                    let city = Some(self.vpn_city_input.clone());

                                    let built: Result<VpnProfile, String> = match self.vpn_add_tab {
                                        VpnAddTab::WireGuard => {
                                            WireGuardConfig::parse(&self.vpn_wg_text_input).map(
                                                |cfg| {
                                                    let name = if self.vpn_name_input.trim().is_empty() {
                                                        format!("WireGuard ({})", cfg.endpoint)
                                                    } else {
                                                        self.vpn_name_input.trim().to_string()
                                                    };
                                                    VpnProfile::new_wireguard(name, cfg)
                                                        .with_location(country, state, city)
                                                },
                                            )
                                        }
                                        VpnAddTab::Socks5 | VpnAddTab::Http => {
                                            let host = self.vpn_host_input.trim().to_string();
                                            let port = self.vpn_port_input.trim().parse::<u16>();
                                            let invalid_host = host.is_empty()
                                                || host.len() > 255
                                                || host.chars().any(|c| {
                                                    c.is_whitespace()
                                                        || c.is_control()
                                                        || matches!(c, '/' | '\\' | '@' | '?')
                                                });
                                            if invalid_host {
                                                Err("Enter a valid proxy hostname or IP address."
                                                    .to_string())
                                            } else if let Some(port) = port.ok().filter(|&p| p > 0) {
                                                let default_name = format!("{host}:{port}");
                                                let name = if self.vpn_name_input.trim().is_empty()
                                                {
                                                    default_name
                                                } else {
                                                    self.vpn_name_input.trim().to_string()
                                                };
                                                let prof = if self.vpn_add_tab == VpnAddTab::Socks5
                                                {
                                                    VpnProfile::new_socks5(
                                                        name,
                                                        host,
                                                        port,
                                                        self.vpn_user_input.clone(),
                                                        self.vpn_pass_input.clone(),
                                                    )
                                                } else {
                                                    VpnProfile::new_http_proxy(
                                                        name,
                                                        host,
                                                        port,
                                                        self.vpn_user_input.clone(),
                                                        self.vpn_pass_input.clone(),
                                                    )
                                                };
                                                Ok(prof.with_location(country, state, city))
                                            } else {
                                                Err("Enter a valid port number (1–65535)."
                                                    .to_string())
                                            }
                                        }
                                    };

                                    match built {
                                        Ok(profile) => {
                                            self.saved.vpn.profiles.push(profile.clone());
                                            self.saved.save();
                                            self.vpn_name_input.clear();
                                            self.vpn_country_input.clear();
                                            self.vpn_state_input.clear();
                                            self.vpn_city_input.clear();
                                            self.vpn_wg_text_input.clear();
                                            self.vpn_host_input.clear();
                                            self.vpn_user_input.clear();
                                            self.vpn_pass_input.clear();
                                            self.vpn_form_error = None;
                                            if save_and_connect {
                                                connect_profile = Some(profile);
                                            } else {
                                                self.show_osd("VPN profile saved");
                                            }
                                        }
                                        Err(msg) => {
                                            self.vpn_form_error = Some(msg);
                                        }
                                    }
                                }
                            });
                        }
                    }
                });
            });

        self.show_vpn_modal = open;

        if refresh_express {
            self.vpn.refresh_expressvpn(ctx.clone());
        }
        if let Some(proto) = set_protocol_req {
            self.vpn.set_express_protocol(proto, ctx.clone());
        }
        if import_wg_dialog {
            self.import_wireguard_conf_dialog();
        }
        if let Some(id) = delete_profile_id {
            if self.vpn.active_profile_id() == Some(id.as_str()) {
                self.disconnect_vpn(ctx);
            }
            self.saved.vpn.profiles.retain(|p| p.id != id);
            if self.saved.vpn.last_profile_id.as_deref() == Some(id.as_str()) {
                self.saved.vpn.last_profile_id = None;
            }
            self.saved.save();
            self.show_osd("VPN profile removed");
        }
        if disconnect_now {
            self.disconnect_vpn(ctx);
        }
        if recheck_ip {
            self.vpn.check_external_ip(ctx.clone());
        }
        if let Some(rid) = connect_express_region_id {
            self.connect_express_region(ctx, rid);
        }
        if let Some(prof) = connect_profile {
            self.connect_vpn_profile(ctx, prof);
        }
    }
}

impl eframe::App for SubePlayApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
            if self.last_pointer_pos != Some(pos) {
                self.last_pointer_pos = Some(pos);
                self.last_pointer_move = Instant::now();
            }
        }

        // Handle completed background multi-channel M3U / PLS / Famelack JSON feed probes.
        self.poll_feed_probes();

        // Handle completed background YouTube Live HLS resolutions.
        self.poll_youtube_resolutions();

        // Handle completed background YouTube search queries.
        self.poll_youtube_searches();

        // Poll built-in VPN & ExpressVPN connection / IP check events.
        for vpn_update in self.vpn.poll(ctx) {
            match vpn_update {
                VpnStateUpdate::Connected {
                    display_name,
                    proxy_url,
                    express_region_id,
                } => {
                    self.player.set_http_proxy(proxy_url.as_deref());
                    if let Some(rid) = express_region_id {
                        if let Some(reg) = self.vpn.find_region(&rid).cloned() {
                            self.vpn_selected_country = reg.country;
                            self.vpn_selected_state = reg.state.unwrap_or_default();
                            self.vpn_selected_region_id = reg.id;
                        }
                    }
                    self.show_osd(format!("VPN connected: {display_name}"));
                    if let Some(pending_idx) = self.pending_default_stream_idx.take() {
                        self.start_or_probe_item(ctx, pending_idx, true);
                    }
                }
                VpnStateUpdate::Disconnected { message } => {
                    self.player.set_http_proxy(None);
                    if !self
                        .stop_if_kill_switch_active("VPN disconnected — Kill Switch stopped stream")
                    {
                        self.show_osd(message);
                    }
                }
                VpnStateUpdate::ProtocolChanged(proto) => {
                    self.show_osd(format!(
                        "ExpressVPN protocol: {}",
                        expressvpn::protocol_label(&proto)
                    ));
                }
                VpnStateUpdate::Error(msg) => {
                    self.player.set_http_proxy(None);
                    if !self.stop_if_kill_switch_active("VPN error — Kill Switch stopped stream") {
                        self.show_osd(format!("VPN error: {msg}"));
                    }
                }
            }
        }

        // Pump libmpv events non-blockingly.
        let events = self.player.poll_events();
        for ev in events {
            match ev {
                PlayerEvent::EndOfFile => {
                    let is_channel_feed = self
                        .playlist
                        .current_item()
                        .is_some_and(|it| !it.channels.is_empty());
                    if !is_channel_feed {
                        self.play_next(true);
                    }
                }
                PlayerEvent::FileLoaded => {
                    if let Some(uri) = self
                        .playlist
                        .current_item()
                        .map(|it| it.active_playback_uri().to_string())
                    {
                        self.working_channels.insert(uri.clone());
                        self.saved.clear_channel_failed(&uri);
                    }
                    if let Ok(r) = self.renderer.lock() {
                        r.mark_dirty();
                    }
                }
                PlayerEvent::VideoReconfig => {
                    if let Ok(r) = self.renderer.lock() {
                        r.mark_dirty();
                    }
                }
                PlayerEvent::Error(msg) => {
                    if let Some((uri, ch_label)) = self.playlist.current_item().map(|it| {
                        (
                            it.active_playback_uri().to_string(),
                            it.active_display_title(),
                        )
                    }) {
                        self.working_channels.remove(&uri);
                        self.saved.mark_channel_failed(&uri, &msg);
                        self.show_osd(format!("{ch_label}: {msg}"));
                    } else {
                        self.show_osd(format!("Playback error: {msg}"));
                    }
                }
            }
        }

        // Update OS window title only when it changes.
        let win_title = if let Some(item) = self.playlist.current_item() {
            if !item.channels.is_empty() {
                format!("{} — SubePlay", item.active_display_title())
            } else if !self.player.state.media_title.is_empty() {
                format!("{} — SubePlay", self.player.state.media_title)
            } else {
                format!("{} — SubePlay", item.title)
            }
        } else if !self.player.state.media_title.is_empty() {
            format!("{} — SubePlay", self.player.state.media_title)
        } else {
            "SubePlay".to_string()
        };
        if win_title != self.last_window_title {
            self.last_window_title = win_title.clone();
            ctx.send_viewport_cmd(ViewportCommand::Title(win_title));
        }

        self.handle_file_drops(ctx);
        self.handle_shortcuts(ctx);

        let show_chrome = !self.fullscreen
            || self.show_stream_modal
            || self.show_search_modal
            || self.show_vpn_modal
            || self.show_vpn_quick_picker
            || self.last_pointer_move.elapsed() < Duration::from_secs(3);

        if show_chrome {
            self.show_top_bar(ctx);
            self.show_channels_panel(ctx);
            self.show_playlist_panel(ctx);
            self.show_transport_bar(ctx);
        }

        self.show_video_area(ctx);
        self.show_search_modal_window(ctx);
        self.show_stream_modal_window(ctx);
        self.show_vpn_modal_window(ctx);
        self.show_vpn_quick_picker_popover(ctx);

        let active_video = self.player.state.is_loaded
            && !self.player.state.paused
            && !self.player.state.buffering
            && self.player.state.video_width > 0;
        let has_osd = self
            .osd
            .as_ref()
            .is_some_and(|o| Instant::now() < o.expires_at);
        let vpn_busy = self.vpn.is_busy();

        if self.player.state.is_loading
            || self.player.state.buffering
            || self.probing_feeds > 0
            || self.resolving_youtube
            || self.search_yt_loading
            || has_osd
            || vpn_busy
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else if self.show_vpn_modal && self.vpn.is_connected() {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if self.player.state.is_loaded && !active_video {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if active_video {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let Some(bridge) = self.dash_bridge.take() {
            bridge.shutdown();
        }
        self.vpn.stop_local_bridge();
        self.saved.volume = self.player.state.volume;
        self.saved.save();

        if let Ok(mut renderer) = self.renderer.lock() {
            renderer.destroy(gl);
        }
        self.player.destroy();
    }
}

/// Paint a soft, smooth radial light bloom using concentric ultra-low-alpha rings.
fn paint_soft_glow(
    painter: &egui::Painter,
    center: Pos2,
    max_radius: f32,
    r: u8,
    g: u8,
    b: u8,
    peak_alpha: u8,
) {
    const STEPS: usize = 16;
    let step_alpha = ((peak_alpha as f32) / (STEPS as f32)).max(1.0) as u8;
    for i in 0..STEPS {
        let frac = 1.0 - (i as f32 / STEPS as f32);
        let radius = max_radius * (0.22 + 0.78 * frac);
        painter.circle_filled(
            center,
            radius,
            Color32::from_rgba_unmultiplied(r, g, b, step_alpha),
        );
    }
}

/// Vector-painted Apple Liquid Glass SubePlay emblem (avoids missing Unicode glyph boxes).
fn paint_subeplay_emblem(ui: &mut egui::Ui, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter();
    let c = rect.center();
    let r = size * 0.48;
    p.circle_filled(c, r, ACCENT);
    p.circle_filled(
        Pos2::new(c.x - r * 0.2, c.y - r * 0.25),
        r * 0.55,
        Color32::from_rgba_unmultiplied(140, 220, 255, 95),
    );
    p.circle_stroke(
        c,
        r,
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 130)),
    );
    let tri = vec![
        Pos2::new(c.x - r * 0.22, c.y - r * 0.34),
        Pos2::new(c.x - r * 0.22, c.y + r * 0.34),
        Pos2::new(c.x + r * 0.38, c.y),
    ];
    p.add(egui::Shape::convex_polygon(tri, Color32::WHITE, Stroke::NONE));
}

fn glass_shadow() -> egui::Shadow {
    egui::Shadow {
        offset: [0, 12],
        blur: 32,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, 138),
    }
}

fn glass_modal_frame() -> Frame {
    Frame::new()
        .fill(BG_GLASS_DOCK)
        .stroke(Stroke::new(1.0_f32, BORDER_SPECULAR))
        .shadow(glass_shadow())
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(18))
}

fn configure_theme(ctx: &egui::Context) {
    // Load clean native OS UI & monospace fonts when available (with egui emoji/symbol fallbacks).
    {
        let (prop_candidates, mono_candidates): (&[&str], &[&str]) = if cfg!(target_os = "macos") {
            (
                &["/System/Library/Fonts/SFNS.ttf"],
                &["/System/Library/Fonts/SFNSMono.ttf"],
            )
        } else if cfg!(target_os = "windows") {
            (
                &[
                    r"C:\Windows\Fonts\segoeui.ttf",
                    r"C:\Windows\Fonts\arial.ttf",
                ],
                &[
                    r"C:\Windows\Fonts\CascadiaMono.ttf",
                    r"C:\Windows\Fonts\consola.ttf",
                ],
            )
        } else {
            (
                &[
                    "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
                    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
                    "/usr/share/fonts/TTF/DejaVuSans.ttf",
                ],
                &[
                    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
                    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
                ],
            )
        };

        let mut fonts = egui::FontDefinitions::default();
        let mut loaded_any = false;
        for path in prop_candidates {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert("os_sans".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
                if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                    fam.insert(0, "os_sans".to_owned());
                }
                loaded_any = true;
                break;
            }
        }
        for path in mono_candidates {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert("os_mono".to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
                if let Some(fam) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                    fam.insert(0, "os_mono".to_owned());
                }
                loaded_any = true;
                break;
            }
        }
        if loaded_any {
            ctx.set_fonts(fonts);
        }
    }

    let mut style = (*ctx.style()).clone();
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.combo_height = 280.0;
    ctx.set_style(style);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_GLASS_DOCK;
    visuals.panel_fill = BG_PANEL;
    visuals.extreme_bg_color = Color32::from_rgba_unmultiplied(12, 14, 22, 220);
    visuals.faint_bg_color = BG_ELEVATED;
    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.menu_corner_radius = CornerRadius::same(12);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_SPECULAR);
    visuals.window_shadow = glass_shadow();
    visuals.popup_shadow = glass_shadow();
    visuals.selection.bg_fill = ACCENT;
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(9);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(9);
    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(9);
    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_SPECULAR);
    visuals.widgets.active.corner_radius = CornerRadius::same(9);
    visuals.widgets.active.bg_fill = ACCENT;
    visuals.widgets.active.weak_bg_fill = ACCENT;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.open.corner_radius = CornerRadius::same(9);
    visuals.widgets.open.bg_fill = BG_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, ACCENT_HOVER);
    visuals.hyperlink_color = FEED_CYAN;
    ctx.set_visuals(visuals);
}

fn styled_button(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let fill = if active { ACCENT } else { BG_ELEVATED };
    let text_color = if active { Color32::WHITE } else { TEXT_PRIMARY };
    let stroke = if active {
        Stroke::new(1.0_f32, ACCENT_HOVER)
    } else {
        Stroke::new(1.0_f32, BORDER_SUBTLE)
    };
    ui.add(
        egui::Button::new(RichText::new(label).size(12.5).color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(9)),
    )
}

fn styled_large_button(ui: &mut egui::Ui, label: &str, primary: bool) -> egui::Response {
    let fill = if primary { ACCENT } else { BG_ELEVATED };
    let text_color = if primary { Color32::WHITE } else { TEXT_PRIMARY };
    let stroke = if primary {
        Stroke::new(1.0_f32, ACCENT_HOVER)
    } else {
        Stroke::new(1.0_f32, BORDER_SPECULAR)
    };
    ui.add(
        egui::Button::new(RichText::new(label).size(13.5).strong().color(text_color))
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(12))
            .min_size(Vec2::new(165.0, 40.0)),
    )
}

fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "00:00".to_string();
    }
    let total = seconds.floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// Returns related search terms for common live TV / sports / genre keywords so queries like
/// "football" or "movies" also surface matching channels across IPTV and Famelack feeds.
fn expand_search_aliases(token: &str) -> &'static [&'static str] {
    match token {
        "football" => &["football", "nfl", "soccer", "futbol", "espn", "sports"],
        "nfl" => &["nfl", "football", "sports"],
        "soccer" => &["soccer", "futbol", "football", "fifa", "sports"],
        "basketball" => &["basketball", "nba", "sports"],
        "baseball" => &["baseball", "mlb", "sports"],
        "hockey" => &["hockey", "nhl", "sports"],
        "news" => &["news", "noticias", "24h", "cnn", "bbc", "nhk", "tbs", "ann"],
        "movie" | "movies" => &["movie", "movies", "cinema", "film", "classic"],
        "anime" => &["anime", "animation", "anileap", "kids"],
        "music" => &["music", "mtv", "radio", "jazz", "lofi"],
        _ => &[],
    }
}

/// Searches across all loaded playlist feeds, ranking exact/name matches first and deduplicating
/// identical channel stream URLs while preserving their source feed label.
fn search_loaded_feeds(items: &[MediaItem], raw_query: &str, max_results: usize) -> Vec<FeedSearchHit> {
    let q_lower = raw_query.trim().to_ascii_lowercase();
    if q_lower.is_empty() || max_results == 0 {
        return Vec::new();
    }
    let tokens: Vec<&str> = q_lower.split_whitespace().collect();
    let mut hits = Vec::new();
    let mut seen_urls = HashSet::new();

    for (pl_idx, item) in items.iter().enumerate() {
        for (ch_idx, ch) in item.channels.iter().enumerate() {
            let name_low = ch.name.to_ascii_lowercase();
            let country_low = ch.effective_country().to_ascii_lowercase();
            let group_low = ch.group.to_ascii_lowercase();

            let mut score: u32 = 0;
            if name_low == q_lower {
                score = 100;
            } else if name_low.contains(&q_lower) {
                score = 80;
            } else {
                let mut all_matched = true;
                let mut token_score: u32 = 0;
                for tok in &tokens {
                    if name_low.contains(tok) {
                        token_score += 30;
                    } else if country_low.contains(tok) || group_low.contains(tok) {
                        token_score += 18;
                    } else {
                        let aliases = expand_search_aliases(tok);
                        if aliases.iter().any(|a| {
                            name_low.contains(a) || group_low.contains(a)
                        }) {
                            token_score += 12;
                        } else {
                            all_matched = false;
                            break;
                        }
                    }
                }
                if all_matched {
                    score = token_score;
                }
            }

            if score > 0 && seen_urls.insert(ch.url.clone()) {
                hits.push(FeedSearchHit {
                    playlist_idx: pl_idx,
                    channel_idx: ch_idx,
                    score,
                    feed_title: item.title.clone(),
                    channel: ch.clone(),
                });
            }
        }
    }

    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.channel.name.cmp(&b.channel.name)));
    hits.truncate(max_results);
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ch(name: &str, url: &str, group: &str, country: &str) -> FeedChannel {
        FeedChannel {
            number: None,
            name: name.to_string(),
            url: url.to_string(),
            group: group.to_string(),
            categories: vec![group.to_string()],
            country_code: None,
            country: country.to_string(),
            tvg_id: None,
            user_agent: None,
            referrer: None,
            origin: None,
        }
    }

    #[test]
    fn searches_across_multiple_feeds_with_aliases_and_deduplication() {
        let mut feed1 = MediaItem::from_uri("https://example.com/f1.m3u", Some("Japan Feed".into()));
        feed1.set_channels(vec![
            mk_ch("TBS NEWS DIG", "https://example.com/tbs", "News", "Japan"),
            mk_ch("NHK World", "https://example.com/nhk", "News", "Japan"),
        ]);

        let mut feed2 = MediaItem::from_uri("https://example.com/f2.json", Some("Global Feed".into()));
        feed2.set_channels(vec![
            // Duplicate URL of TBS NEWS DIG should be deduped.
            mk_ch("TBS NEWS DIG", "https://example.com/tbs", "YouTube Live", "Japan"),
            mk_ch("NFL Network", "https://example.com/nfl", "Sports", "United States"),
            mk_ch("Football Daily", "https://example.com/fb", "Sports", "United Kingdom"),
        ]);

        let items = vec![feed1, feed2];

        // Alias search: "football" matches both direct "Football Daily" (ranked higher) and "NFL Network"
        let fb = search_loaded_feeds(&items, "football", 10);
        assert_eq!(fb.len(), 2);
        assert_eq!(fb[0].channel.name, "Football Daily");
        assert_eq!(fb[1].channel.name, "NFL Network");

        // Cross-feed deduplication
        let tbs = search_loaded_feeds(&items, "TBS", 10);
        assert_eq!(tbs.len(), 1);
        assert_eq!(tbs[0].feed_title, "Japan Feed");
    }
}
