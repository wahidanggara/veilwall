# veilwall

> **Your desktop, in motion.**

Ultra-lightweight Windows video wallpaper engine built with pure Rust, Win32, Direct3D 11, and Media Foundation (`IMFMediaEngine`). Zero bundled FFmpeg, libmpv, WebView2, or GUI frameworks — just native Windows APIs.

## Features

- **Per-monitor video wallpapers** — tick the monitors you want a wallpaper on and change the video of each one independently. Unticked monitors keep your normal static wallpaper (and use no extra memory).
- **Span mode** — stretch a single video across all monitors as one virtual canvas.
- **Seamless looping** — each monitor keeps a pre-buffered standby player and swaps to it at the loop point, so the loop has no freeze and loses at most 1–2 frames (costs ~50% more memory; set `seamless_loop = false` to use a single player that restarts ~120 ms early instead).
- **Scaling modes** — Fill, Fit, Stretch.
- **Playback controls** — mute, volume, playback rate (0.5x / 1.0x / 1.5x).
- **Auto-pause rules** — pause on fullscreen, maximized windows (checked per monitor, hidden/cloaked system windows are ignored), battery power, Battery Saver, or session lock.
- **Playlist** — cycle through multiple videos at a configurable interval.
- **Start with Windows** — auto-launch via registry run key.
- **Tray icon** — all settings via a native system tray context menu, with a custom app icon (`assets/icon.ico`, embedded in the exe).
- **Tiny footprint** — ~9 MB private memory with no media; ~94 MB per 1080p60 monitor.

## Requirements

- Windows 10 or Windows 11 (both legacy `WorkerW` and Windows 11 24H2/25H2+ `Progman` raised desktop layouts are supported)
- Rust toolchain (`rustup`, MSVC target `x86_64-pc-windows-msvc`)
- Visual Studio Build Tools (**Desktop development with C++** workload)

## Build

```powershell
git clone https://github.com/<you>/veilwall.git
cd veilwall
cargo build --release
.\target\release\veilwall.exe
```

The release binary is at `target/release/veilwall.exe` (~2–4 MB stripped).

## Usage

Right-click the `veilwall` system tray icon to:

- Choose a video file
- Play the next playlist item
- Toggle pause / mute
- Switch scaling mode (Fill / Fit / Stretch)
- Set playback rate (0.5x / 1.0x / 1.5x)
- Toggle auto-pause rules
- Toggle span-monitors mode
- Tick / untick which monitors show a wallpaper ("Show DISPLAY…")
- Change the video of each monitor individually
- Toggle Start with Windows
- Open `config.toml`
- Exit

## Configuration

Settings persist at `%APPDATA%\veilwall\config.toml`. The file is created on first run and can also be edited by hand:

```toml
video_path = 'C:\Wallpapers\loop.mp4'
playlist = [
    'C:\Wallpapers\loop.mp4',
    'C:\Wallpapers\night.mp4',
]
playlist_interval_mins = 15
muted = true
volume = 0.5
playback_rate = 1.0
scale_mode = "fill"
pause_on_fullscreen = true
pause_on_maximized = true
pause_on_battery = true
pause_on_battery_saver = true
span_monitors = false
seamless_loop = true    # standby player per monitor for gap-free loops (+~50% memory)
monitors_initialized = true
selected_monitors = ["DISPLAY1", "DISPLAY2"]
monitor_videos = []
```

### Per-monitor videos

When `span_monitors = false`, each selected monitor gets its own player window. To assign a different video to a specific monitor, use the tray menu → per-monitor video changer, or add entries to `monitor_videos`:

```toml
[[monitor_videos]]
device = "DISPLAY2"
video = 'C:\Wallpapers\secondary.mp4'
```

`selected_monitors` lists the monitors that get a wallpaper; an empty list means **no** monitor is active. On first run (`monitors_initialized = false`) every detected monitor is selected once, after which you manage the list from the tray. A monitor plugged in later is not selected automatically — tick it in the tray menu.

Monitors without their own `monitor_videos` entry use the global `video_path`.

## Supported formats & codecs

| Format | Codec | Notes |
| :--- | :--- | :--- |
| `.mp4`, `.wmv` | H.264 | Native hardware decode out of the box |
| `.mp4` | HEVC (H.265) | Requires Microsoft Store HEVC Video Extensions |
| `.mkv`, `.webm` | VP9 / AV1 | Requires Microsoft Store video extensions |

**Recommended encoding:** H.264, 8-bit, matching your monitor resolution, 30 fps, no audio stream if you want the lowest GPU/CPU usage.

On laptops, assign `veilwall.exe` to **Power saving** under Windows Settings → System → Display → Graphics for optimal battery life.

## Memory & performance

| Scenario | Private memory |
| :--- | :--- |
| No media loaded | ~9 MB |
| One 1080p60 monitor | ~94 MB |
| Two 1080p60 monitors | ~188 MB (~340 MB working set with `seamless_loop = true`) |

Memory scales with the number of active monitors and video resolution, not with playback duration (no leak).

**4K / very high bitrate videos are expensive.** Every active monitor decodes its own copy of the video. Measured on an Intel HD 5500 with a 4K60 H.264 clip at ~266 Mbps:

| Scenario | Memory | Loop stall |
| :--- | :--- | :--- |
| 4K 266 Mbps, two monitors | ~545 MB (~800 MB at 1.5× speed) | ~750 ms |
| 4K 266 Mbps, one monitor | ~290 MB | ~270 ms |
| Same clip re-encoded to 1080p ~15–25 Mbps, two monitors | ~200–240 MB | ~60–130 ms |

For wallpapers, 1080p (or the monitor's native resolution) at 15–25 Mbps looks the same and is far lighter and smoother, e.g.
`ffmpeg -i in.mp4 -vf scale=1920:1080 -c:v libx264 -crf 20 -maxrate 25M -bufsize 50M -g 60 -an out.mp4`

## Security & privacy

- **No network access, no telemetry, no child processes.** veilwall only reads your video files and writes `%APPDATA%\veilwall\config.toml`; it never opens a network connection.
- **Runs as a normal user.** No admin rights are needed. The only system change is the optional "Start with Windows" entry in `HKCU\...\Run`, which you toggle from the tray menu.
- **Hardened binary:** ASLR (high entropy), DEP, Control Flow Guard, and DLL loading restricted to System32.
- **Safe config handling:** the config is written atomically, values are clamped to valid ranges, and a config file that cannot be parsed is kept as `config.toml.bad` instead of being overwritten.
- **Only local video files are opened.** A video path must be an existing local file with a video extension (`mp4`, `m4v`, `mov`, `wmv`, `mkv`, `webm`, `avi`). Network paths (`\\server\share`), device paths, relative paths and other file types in `config.toml` are refused, so a tampered config cannot make veilwall contact a network share or open arbitrary files. When a video is refused (or Windows cannot open it) veilwall shows a one-time tray notification with the file name and the reason, instead of silently leaving the wallpaper empty.
- Videos are decoded by Windows Media Foundation (the OS codecs). Only open videos from sources you trust and keep Windows updated, as for any media player.
- **Verify your download:** each release ships a `veilwall.exe.sha256` checksum (`Get-FileHash veilwall.exe -Algorithm SHA256`). Release builds can be Authenticode-signed (see DEVELOPMENT.md); an unsigned build may trigger a Windows SmartScreen warning on first run.
- Dependencies are checked with `cargo audit` (RustSec); no known vulnerabilities at release time.

## Architecture

| Layer | Technology | Purpose |
| :--- | :--- | :--- |
| Language | Rust (Edition 2024) | Native performance, small binary |
| Win32 bindings | `windows` 0.62.2 / `windows-core` 0.62.2 | Direct Win32, D3D11, DXGI, Media Foundation access |
| Decode & render | Direct3D 11 + `IMFMediaEngineEx` | Hardware-accelerated playback, no external codec bundles |
| Desktop integration | `Progman` / `SHELLDLL_DefView` / `WorkerW` | Wallpaper layer behind desktop icons on Win10 and Win11 |
| Tray UI | `Shell_NotifyIconW` + `rfd` 0.17 | Native system tray + file picker, no GUI framework |
| Icon | `embed-resource` (build-time only) | Embeds `assets/icon.ico` into the exe; no runtime dependency |
| Config | `serde` + `toml` 0.8 | `%APPDATA%\veilwall\config.toml` |

## License

MIT — see [LICENSE](LICENSE) for details.

## Contributing

See [DEVELOPMENT.md](DEVELOPMENT.md) for the architecture, module reference, build notes, and troubleshooting.

Pull requests and issues are welcome. This is a small, dependency-free project — please keep changes minimal and avoid adding heavy dependencies.

