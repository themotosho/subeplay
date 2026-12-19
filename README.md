# SubePlay

A cross-platform, Apple-inspired frosted glass native video & IPTV player built in **Rust** with **`libmpv`** and **`egui` (`eframe`)** for **macOS**, **Windows**, and **Linux**.

## Features

- **Live TV Feeds (IPTV & Famelack)** — Automatically loads the Japan IPTV channel lineup (`https://iptv-org.github.io/iptv/countries/jp.m3u`) on startup, with one-click switching to **Famelack Japan Live TV**, **Global Live TV**, and **Famelack Global TV**, plus direct pasting of `famelack.com/tv/...` links and built-in live HLS resolution for YouTube Live channels. Includes per-channel `Referer`, `User-Agent`, and `Origin` header support.
- **Universal Format & Codec Support** — Plays MKV, MP4, MOV, AVI, WebM, TS, FLAC, MP3, Opus, and more via `libmpv` / FFmpeg with hardware acceleration (`hwdec=auto-safe`).
- **First-Class Network Streaming** — Open **HTTP/HTTPS**, **HLS (`.m3u8`)**, **MPEG-DASH (`.mpd`)**, **RTSP** (with selectable TCP/UDP/HTTP transport), **RTMP**, and `yt-dlp`-supported URLs (`Cmd/Ctrl + N`). Includes a buffered cache indicator on the seek bar, live stream badge, configurable cache duration, recent streams history, and quick streams.
- **Built-in VPN & ExpressVPN Location Picker** — Select specific **Countries, States/Provinces, and Cities** directly from the top-bar quick picker or VPN modal (`V`) using your installed **ExpressVPN** account (`expressvpnctl`, 190+ global locations across all 50 US states, Canada, Australia, UK, Europe, and Asia, with favorites, recents, instant search, and protocol switching), or connect via userspace **WireGuard** (`.conf`), **SOCKS5**, or **HTTP Proxy** profiles. Includes an app-level **Kill Switch** and external IP/location verification.
- **Apple-Inspired Frosted Glass Controls** — Translucent floating glass transport dock, frosted sidebars & modals, SF Pro typography on macOS, interactive capsule timeline with hover preview, `0%–150%` volume boost, audio & subtitle track switching, external subtitle loading (`.srt`, `.ass`, `.vtt`, etc.), playback speed (`0.25x–4.0x`), frame stepping, loop/shuffle playlist sidebar, drag-and-drop, glass HUD toasts, and auto-hiding fullscreen chrome.

## Keyboard Shortcuts

| Shortcut | Action |
| --- | --- |
| `Space` | Play / Pause |
| `Left` / `Right` | Seek -5s / +5s (`Shift` for ±30s) |
| `Up` / `Down` | Volume +5% / -5% (up to 150%) |
| `M` | Mute / Unmute |
| `F` / Double-click | Toggle Fullscreen (`Esc` to exit) |
| `[` / `]` / `Backspace` | Decrease / Increase / Reset playback speed |
| `,` / `.` | Frame step backward / forward |
| `Cmd/Ctrl + K` | Search across all Live TV feeds & public YouTube Live streams |
| `Cmd/Ctrl + O` | Open local media file(s) |
| `Cmd/Ctrl + N` | Open Network Stream dialog |
| `C` | Toggle Channels browser sidebar |
| `PageUp` / `PageDown` | Previous / Next channel in active feed or stream |
| `P` | Toggle Streams & Playlist sidebar |
| `V` | Toggle Built-in VPN & Proxy dialog |

## Portable Builds (macOS, Windows & Linux)

**SubePlay** supports **Portable Mode** across all three desktop OSes:
- Place a `portable_data/` folder (or `subeplay-state.json`) next to the executable or `.app` bundle — or pass `--portable` / `SUBEPLAY_PORTABLE=1` — and all settings (favorites, VPN profiles, recent streams, volume, failed channel marks) travel with the app on a USB drive or synced folder.

### Build a Self-Contained Portable Package Locally

- **macOS** (bundles `SubePlay.app` + all `libmpv`/FFmpeg dylibs with zero Homebrew dependency + `.icns` icon):
  ```bash
  ./scripts/package-macos.sh
  # Output: dist/macos/SubePlay.app & dist/SubePlay-macos-<arch>.zip
  ```
- **Windows x64** (portable folder & `.zip` with `subeplay.exe`, `libmpv-2.dll`, and `portable_data/`):
  ```powershell
  .\scripts\package-windows.ps1 -MpvLibDir "$PWD\libs\windows"
  # Output: dist\SubePlay-windows-x64.zip
  ```
- **Linux** (portable folder & `.tar.gz` with bundled `lib/` and `$ORIGIN/lib` rpath):
  ```bash
  ./scripts/package-linux.sh
  # Output: dist/SubePlay-linux-<arch>.tar.gz
  ```

### Automated Cross-OS Releases (GitHub Actions)

Push to GitHub and trigger **Actions → Build Portable SubePlay** (or push a `v*` tag) using [.github/workflows/build-portable.yml](.github/workflows/build-portable.yml) to automatically build downloadable portable packages for **macOS (Apple Silicon)**, **Windows (x64)**, and **Linux (x64)**.

## Building & Running from Source

### macOS

```bash
brew install mpv pkg-config
cargo run --release
```

You can also pass a file or stream URL directly from the terminal:

```bash
cargo run --release -- "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8"
```

### Windows

1. Download the `libmpv` dev package (`mpv-dev-x86_64-*.7z`) from [shinchiro/mpv-winbuild-cmake](https://sourceforge.net/projects/mpv-winbuild/files/libmpv/).
2. Extract `libmpv-2.dll` and `mpv.lib` (or generate `mpv.lib` from `mpv.def` with `lib /def:mpv.def /machine:x64 /out:mpv.lib`) into `libs/windows/` (or set `MPV_LIB_DIR`).
3. Build and place `libmpv-2.dll` next to `subeplay.exe`:

```powershell
$env:MPV_LIB_DIR = "$PWD\libs\windows"
cargo build --release
copy libs\windows\libmpv-2.dll target\release\
.\target\release\subeplay.exe
```

## Notes & Disclaimer

- SubePlay does not host, proxy, or redistribute media streams. Users are responsible for the URLs and playlists they open.
- ExpressVPN CLI integration is unofficial and unaffiliated with ExpressVPN.
- Prebuilt portable packages bundle `libmpv` / FFmpeg libraries; check the licenses of the bundled third-party components if redistributing binaries.

## License

Licensed under the [GNU General Public License v3.0 or later](LICENSE) (`GPL-3.0-or-later`), compatible with bundled GPL `libmpv` / FFmpeg / `x264` / `x265` components.
