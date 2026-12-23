# veilwall — Development Documentation

> **Your desktop, in motion.** (the tagline, also used as the tray icon tooltip)

`veilwall` is a very lightweight **video wallpaper** application for Windows, built with **Rust + Win32 + Direct3D 11 + Media Foundation (`IMFMediaEngine`)**, with no bundled FFmpeg, libmpv, or WebView2/Chromium.

---

## 1. Architecture Overview

All video decoding is delegated to the media pipeline built into Windows (**DXVA2 / D3D11VA**), while desktop window management, the system tray, and the auto-pause rules are handled directly through the Win32 API.

| Component | Technology / API | Purpose |
| :--- | :--- | :--- |
| Language & toolchain | Rust (Edition 2024, MSVC) | Native performance, small binary (~2–4 MB stripped) |
| Win32 bindings | `windows = "0.62.2"` & `windows-core = "0.62.2"` | Direct access to Win32, D3D11, DXGI, Media Foundation |
| Rendering & decode | Direct3D 11 + `IMFMediaEngineEx` | Hardware-accelerated playback with no external codec dependencies |
| Desktop integration | `Progman` / `SHELLDLL_DefView` / `WorkerW` | Supports Windows 10, Win11 ≤23H2, and Win11 24H2/25H2+ |
| UI & file picker | `Shell_NotifyIconW` + `rfd = "0.17"` | Native system tray, no GUI framework |
| Configuration | `serde` + `toml = "0.8"` | Settings stored in `%APPDATA%\veilwall\config.toml` |

---

## 2. Directory Structure

```text
veilwall/
├── Cargo.toml
├── build.rs          # Embeds assets/veilwall.rc (the icon) into the exe via embed-resource
├── .gitignore
├── README.md
├── LICENSE
├── DEVELOPMENT.md
├── assets/
│   ├── icon.ico      # App icon (16–256 px, PNG entries)
│   ├── icon.png      # 256 px preview of the app icon
│   └── veilwall.rc   # Resource script: `1 ICON "assets/icon.ico"`
├── sample/           # Sample video
└── src/
    ├── main.rs       # Single-instance guard, COM/MF init, message loop & event dispatch
    ├── config.rs     # Load/save TOML config, playlist, per-monitor videos & registry autostart
    ├── desktop.rs    # WorkerW/Progman detection & parenting + monitor enumeration
    ├── player.rs     # D3D11 + IMFDXGIDeviceManager + IMFMediaEngineEx + scaling + early-restart loop
    ├── governor.rs   # Auto-pause (fullscreen, maximized, battery/saver, lock screen)
    └── tray.rs       # Native Win32 system tray icon & context menu
```

---

## 3. Module Reference

### `src/main.rs`
- Ensures only one instance runs, using `CreateMutexW` (`Local\VeilWallSingleInstance`).
- Initializes COM (`COINIT_APARTMENTTHREADED`) and Media Foundation (`MFStartup`).
- Registers two window classes: `VeilWallWnd` (the per-monitor video window) and `VeilWallCtrl` (the control & tray window).
- Handles system events:
  - `TaskbarCreated`: restores the tray icon and rebuilds the wallpaper windows if `explorer.exe` restarts.
  - `WM_PLAYER_METADATA`: applies scaling once the video metadata has loaded.
  - `WM_PLAYER_ENDED`: safety net only; restarts the video if the early restart below was missed.
  - `WM_DISPLAYCHANGE`: rebuilds the layout when the resolution or number of monitors changes.
  - `WM_WTSSESSION_CHANGE`: auto-pauses when the screen is locked (`WTS_SESSION_LOCK`) and resumes on unlock (`WTS_SESSION_UNLOCK`).
  - `WM_TIMER` (500 ms): runs `apply_governor()`, the automatic playlist switch, and re-estimates each video's end time (`sync_deadline`).
  - `WM_TIMER` (8 ms, `TIMER_LOOP`): armed only during the last second of a video; restarts it 120 ms before the end (see *Looping* below).
- Cleans up on exit and calls `refresh_static_wallpaper()`.
- `desired_monitors()` / `create_slot()` / `apply_monitor_changes()` manage the per-monitor slots incrementally (existing windows are not recreated).

### `src/config.rs`
- Stores the configuration in `%APPDATA%\veilwall\config.toml`.
- Supports `ScaleMode` (`fill`, `fit`, `stretch`), `muted`, `volume`, `playback_rate`, `playlist`, `playlist_interval_mins`, `span_monitors`, and the auto-pause options.
- **Per-monitor fields**: `selected_monitors: Vec<String>`, `monitor_videos: Vec<MonitorVideo>`, and `monitors_initialized: bool`.
- **Monitor selection semantics**: an empty `selected_monitors` means *no* monitor is active (there is no fallback to all monitors). On first run (`monitors_initialized = false`), `init_monitor_selection()` selects every detected monitor once and then sets the flag to `true`. This fixes an old bug where unticking had no effect because an empty list was treated as "everything selected".
- Methods: `active_media()`, `monitor_video()`, `effective_video()`, `is_monitor_selected()`, `init_monitor_selection()`, `set_monitor_selected()`, `set_monitor_video()`.
- Manages **Start with Windows** through the registry key
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, value `veilwall`.

### `src/desktop.rs`
Automatically handles the two Windows desktop hierarchy layouts:
- **Windows 11 24H2 / 25H2+ (`DesktopHost::Raised24H2`)**: `WorkerW` is a *child* of `Progman`. The video window gets `WS_EX_LAYERED` (alpha `255`), is parented to `Progman`, and is inserted between `SHELLDLL_DefView` (desktop icons) and `WorkerW` (static wallpaper).
- **Windows 10 / 11 ≤23H2 (`DesktopHost::Legacy`)**: the video window is parented to the top-level sibling `WorkerW`.
- Also provides `enumerate_monitors(span)` to support both per-monitor mode and span mode over a single virtual screen (including negative monitor coordinates).
- When attaching on the 24H2 layout, the static-wallpaper `WorkerW` is moved to `HWND_BOTTOM` once instead of directly behind each new video window; the latter pushed every earlier video window behind it (hidden) as soon as more than one monitor was active.
- `monitor_device()` uses `GetMonitorInfoWEx` and `normalize_device()` to strip the `\\.\` prefix from device names so they stay consistent across the app.

### `src/player.rs`
- Creates a hardware `ID3D11Device` with `D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT`.
- Enables D3D11 thread safety via `ID3D11Multithread::SetMultithreadProtected(true)` so Media Foundation's background decode threads are safe.
- Connects the D3D11 device to an `IMFDXGIDeviceManager`, then initializes `IMFMediaEngine` and `IMFMediaEngineEx`.
- `SetLoop(false)` and `SetAutoPlay(false)` are set on initialization: looping is done by the app (see *Looping*), and `load_file` starts playback explicitly.
- The playback rate is stored in `VideoPlayer`, set as the engine's *default* rate and re-applied after every `Load()`. Media Foundation resets the current rate on `SetSource`/`Load`, so before this fix `playback_rate` from `config.toml` was ignored at startup.
- Forwards the `MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA` event to the UI thread via `PostMessageW(WM_PLAYER_METADATA)` to avoid cross-thread COM access.
- Forwards the `MF_MEDIA_ENGINE_EVENT_ENDED` event to the UI thread via `PostMessageW(WM_PLAYER_ENDED)` (fallback only).
- `remaining_ms()` (time left, accounting for the playback rate) and `restart()` (`SetCurrentTime(0)` + `Play()`) back the looping logic.

#### Looping
#### Looping
Media Foundation shows the **same frame for ~125 ms** before it reports end-of-stream, and both its built-in `SetLoop(true)` and the `ENDED` event only fire after that tail (~100-135 ms freeze per loop on an 8 s / 1080p60 clip). veilwall therefore loops by itself. The loop point is found from a wall-clock `deadline`: every governor tick (500 ms) it is re-estimated from the engine (`remaining_ms()`), and during the last second a fast timer (`TIMER_LOOP`, 8 ms) compares it with the system clock only (engine queries take 5-25 ms and block the UI thread, so none are made within `LOOP_QUIET_MS` = 400 ms of the loop point).

**Seamless mode (`seamless_loop = true`, default).** Each monitor owns two players/windows: the active one and a *standby* that is loaded, paused on frame 0 and stacked behind it. At the loop point (`LOOP_EARLY_SEAMLESS_MS` = 0) the standby is played and raised with `SetWindowPos(HWND_TOP)`; the old player is paused and rewound 60 ms later (`SWAP_RESET_MS`), off-screen, and becomes the next standby. No seek happens on screen, so there is no re-prime stall.

Verified with a 240-frame test clip whose luma rises by one step per frame and a 60 Hz screen sampler: the displayed sequence ends on frame ~236-238 of 239 and continues with frame 0, 1, 2... with no repeated frames at the wrap. Swapping 120 ms early (as the single-player mode must) skipped 7-9 frames; swapping 25 ms late held the last frame for ~40 ms. Cost: ~340 MB vs ~230 MB for two 1080p60 monitors. (Plain whole-clip stall metrics are unreliable: static image regions give identical frames at 40-110 ms by themselves.)

**Single-player mode (`seamless_loop = false`).** Seeking a playing engine re-primes its pipeline, so the app restarts the video `LOOP_EARLY_MS` (120 ms) before the end, which skips the last ~7 frames and leaves a ~40 ms stall; restarting later brings the old freeze back (60 ms: 63-77 ms; 30 ms: 68-83 ms). `WM_PLAYER_ENDED` is a safety net that swaps/restarts if the deadline was missed.
- Implements **Fill**, **Fit**, and **Stretch** scaling at the compositor level through `UpdateVideoStream` with `MFVideoNormalizedRect`.

### `src/governor.rs`
- `should_pause_global`: checks the lock screen state, battery (`ACLineStatus == 0`), Battery Saver (`SystemStatusFlag == 1`), and fullscreen state (`SHQueryUserNotificationState`).
- `is_monitor_covered`: scans the visible windows on a given monitor to detect maximized or borderless-fullscreen applications (ignoring `Progman`, `WorkerW`, the taskbar, and `VeilWallWnd`). *Cloaked* windows (`DwmGetWindowAttribute(DWMWA_CLOAKED) != 0`, e.g. background UWP hosts or windows on other virtual desktops) are also ignored, because `IsWindowVisible` still returns `true` for them and their size can fill an entire monitor.

### `src/tray.rs`
- Registers the tray icon via `Shell_NotifyIconW`.
- Provides a native context menu (`CreatePopupMenu` + `TrackPopupMenu`) for choosing a video, next playlist item, pause/resume, mute, scale mode, playback speed (`0.5x`, `1.0x`, `1.5x`), auto-pause options, span monitors, autostart, opening the config file, and exit.
- Monitor menu: a **"Show DISPLAY…"** checkbox per monitor to show/hide it, and a per-monitor video picker. The "All Monitors" option has been removed.
- The tray icon is loaded from resource #1 in the exe via `LoadImageW` (falling back to `IDI_APPLICATION`).

---

## 4. Setup & Build

### Prerequisites
- Windows 10 or Windows 11 (x64).
- Rust toolchain (`rustup`, target `x86_64-pc-windows-msvc`).
- Visual Studio Build Tools (**Desktop development with C++**).

### Important `Cargo.toml` configuration
Make sure `Cargo.toml` includes `windows-core = "0.62.2"` and the required features:

```toml
[dependencies]
rfd = "0.17"
serde = { version = "1", features = ["derive"] }
toml = "0.8"
windows-core = "0.62.2"

[dependencies.windows]
version = "0.62.2"
features = [
    "Win32_Foundation",
    "Win32_Graphics_Direct3D",
    "Win32_Graphics_Direct3D11",
    "Win32_Graphics_Dwm",
    "Win32_Graphics_Dxgi",
    "Win32_Graphics_Dxgi_Common",
    "Win32_Graphics_Gdi",
    "Win32_Media_MediaFoundation",
    "Win32_Security",
    "Win32_System_Com",
    "Win32_System_LibraryLoader",
    "Win32_System_Power",
    "Win32_System_Registry",
    "Win32_System_RemoteDesktop",
    "Win32_System_Threading",
    "Win32_UI_Shell",
    "Win32_UI_WindowsAndMessaging",
]

[profile.release]
opt-level = "z"
lto = "fat"
codegen-units = 1
panic = "abort"
strip = true

[build-dependencies]
embed-resource = "3"
```

`embed-resource` is used only at compile time (through `build.rs`) to embed `assets/icon.ico` into the exe (resource #1, loaded for the tray icon); it adds no runtime dependency. The icon is a fixed asset of veilwall: there is no icon switching or customisation feature in the app.

### Testing & security checks
- `cargo test` runs unit tests for config parsing/clamping, monitor selection, per-monitor video override and the file-URI builder (reserved characters such as `%`, `#`, `?` are escaped so a file name cannot change the URI).
- `cargo clippy --release` should report no warnings; `cargo audit` should report no vulnerabilities.
- Hardening: `.cargo/config.toml` enables Control Flow Guard, and `build.rs` passes `/DEPENDENTLOADFLAG:0x800` (System32-only DLL search for implicit imports). ASLR/DEP come from the Rust MSVC defaults.
- UI-thread rule: file dialogs are modal, so they are run *outside* the `APP` `RefCell` borrow (see `pick_video_file` and `ctrl_wnd_proc`); window procedures use `try_borrow*` so a re-entrant message can never panic (and, with `panic = "abort"`, kill the process).
- Media path policy: `config::is_allowed_media_path` (used by `VideoPlayer::load_file`) allows only absolute, existing, local files with a known video extension, and rejects UNC/device paths (`\\server\share`, `\\.\...`, `\\?\UNC\...`). It deliberately does *not* delete rejected entries from the config (a disconnected external drive must not erase the user's playlist). Instead `MonitorSlot::load` calls `report_rejected_video`, which shows a warning balloon through `tray::notify_warning_once` (`Shell_NotifyIconW` with `NIF_INFO`, de-duplicated per path for the run) using the reason from `config::media_path_problem`.

### Releasing
`powershell -ExecutionPolicy Bypass -File scripts\release.ps1` runs the tests, builds with `--locked` (so `Cargo.lock`, which is committed, decides the exact dependency versions) and writes `dist\veilwall.exe` plus `dist\veilwall.exe.sha256`. To Authenticode-sign the exe, set `VEILWALL_SIGN_THUMBPRINT` to the thumbprint of a code-signing certificate in the CurrentUser\My store (optional `VEILWALL_TIMESTAMP_URL`); `signtool` from the Windows SDK is required. Without a certificate the script warns and leaves the exe unsigned. Run `cargo audit` before every release.
### Build & run
```powershell
cargo build --release
.\target\release\veilwall.exe
```

The compiled binary is at `target\release\veilwall.exe`.

---

## 5. Troubleshooting & Build Fixes

| Problem | Cause | Solution |
| :--- | :--- | :--- |
| `failed to select a version for windows` | The `"implement"` feature is not valid in `windows = "0.62.2"` | Remove `"implement"` from `features` in `Cargo.toml` |
| `E0433: cannot find windows_core` / `E0277: IUnknownImpl` | The `#[implement]` macro requires `windows-core` explicitly | Add `windows-core = "0.62.2"` to `[dependencies]` |
| `E0432: unresolved import CreateMutexW` | `CreateMutexW` is gated behind the `Win32_Security` feature | Add `"Win32_Security"` to the `windows` `features` |
| `E0432: unresolved import ID3D10Multithread` | The interface in `Direct3D11` is named `ID3D11Multithread` | Rename `ID3D10Multithread` to `ID3D11Multithread` in `src/player.rs` |
| Duplicate windows when changing monitors | `is_monitor_selected` fails to match because of the `\\.\` prefix | Make sure `normalize_device()` is applied to every device name |
| One monitor's video never plays (always paused) while other monitors are fine | `is_monitor_covered` counted a *cloaked* window (e.g. `Microsoft Text Input Application`, class `Windows.UI.Core.CoreWindow`, 1920×1080) as a fullscreen window covering the monitor | `governor.rs` ignores windows with `DWMWA_CLOAKED != 0` (requires the `Win32_Graphics_Dwm` feature) |
| A visible freeze (~100+ ms) at every loop | MF holds the last frame ~125 ms before end-of-stream; both `SetLoop(true)` and `ENDED` come after it | Swap to the pre-buffered standby player at the loop point (`MonitorSlot::swap_to_standby`); single-player mode restarts `LOOP_EARLY_MS` early | 
| `playback_rate` in `config.toml` has no effect after start | MF resets the playback rate on `SetSource`/`Load` | `VideoPlayer` stores the rate, sets the default rate, and re-applies it after `Load()` |
| "Show Display N" cannot be unticked | An empty `selected_monitors` was treated as "all selected", plus a fallback to all monitors in `desired_monitors()` | Empty = nothing active; `init_monitor_selection()` fills the list once on first run; the fallback was removed |

---

## 6. Video Formats & Codecs

- **H.264 (`.mp4`, `.wmv`)**: supported out of the box on Windows with hardware decoding.
- **HEVC (H.265), VP9/WebM, AV1**: require the corresponding Microsoft Store video extensions.
- **Encoding recommendation**: resolution matching the monitor (or 1080p), 30 fps, H.264 8-bit/NV12 for the lowest GPU usage.

---

## 7. Example `config.toml`

Location: `%APPDATA%\veilwall\config.toml`

```toml
video_path = "C:\\Wallpapers\\loop.mp4"
playlist = [
    "C:\\Wallpapers\\loop.mp4",
    "C:\\Wallpapers\\night.mp4",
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
monitors_initialized = true
selected_monitors = ["DISPLAY1", "DISPLAY2"]
monitor_videos = []
```

### Per-monitor video example
```toml
[[monitor_videos]]
device = "DISPLAY2"
video = "C:\\Wallpapers\\secondary.mp4"
```

