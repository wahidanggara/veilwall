use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW,
};
use windows::core::{HSTRING, PCWSTR, w};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const APP_VALUE: PCWSTR = w!("veilwall");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScaleMode {
    Fill,
    Fit,
    Stretch,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorVideo {
    pub device: String,
    pub video: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Active video path (overrides playlist index 0 when set standalone).
    pub video_path: Option<PathBuf>,
    /// Optional playlist of videos to cycle through.
    pub playlist: Vec<PathBuf>,
    /// Minutes between automatic playlist advances (0 = disabled).
    pub playlist_interval_mins: u64,
    pub muted: bool,
    /// 0.0 to 1.0
    pub volume: f64,
    /// 0.25 to 4.0
    pub playback_rate: f64,
    pub scale_mode: ScaleMode,
    pub pause_on_fullscreen: bool,
    pub pause_on_maximized: bool,
    pub pause_on_battery: bool,
    pub pause_on_battery_saver: bool,
    pub span_monitors: bool,
    /// Keep a second, pre-buffered player per monitor and swap to it at the loop point
    /// for a gap-free loop. On by default; turn it off to save ~60% memory (the single-player
    /// early restart then skips a few frames at each loop).
    pub seamless_loop: bool,
    #[serde(default)]
    pub monitors_initialized: bool,
    #[serde(default)]
    pub selected_monitors: Vec<String>,
    #[serde(default)]
    pub monitor_videos: Vec<MonitorVideo>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            video_path: None,
            playlist: Vec::new(),
            playlist_interval_mins: 0,
            muted: true,
            volume: 0.5,
            playback_rate: 1.0,
            scale_mode: ScaleMode::Fill,
            pause_on_fullscreen: true,
            pause_on_maximized: true,
            pause_on_battery: true,
            pause_on_battery_saver: true,
            span_monitors: false,
            seamless_loop: true,
            monitors_initialized: false,
            selected_monitors: Vec::new(),
            monitor_videos: Vec::new(),
        }
    }
}

impl Config {
    pub fn config_path() -> PathBuf {
        // Never fall back to the current directory: it can be attacker-controlled
        // (e.g. a Downloads folder), which would let a planted config.toml take over.
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Roaming")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("veilwall").join("config.toml")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        match toml::from_str::<Config>(&raw) {
            Ok(mut cfg) => {
                cfg.sanitize();
                cfg
            }
            Err(_) => {
                // Never silently overwrite a config the user edited by hand: keep the
                // unreadable file as config.toml.bad before falling back to defaults.
                let _ = fs::copy(&path, path.with_extension("toml.bad"));
                Self::default()
            }
        }
    }

    /// Clamp values that came from a hand-edited file to safe ranges.
    pub fn sanitize(&mut self) {
        if !self.volume.is_finite() {
            self.volume = 0.5;
        }
        self.volume = self.volume.clamp(0.0, 1.0);
        if !self.playback_rate.is_finite() {
            self.playback_rate = 1.0;
        }
        self.playback_rate = self.playback_rate.clamp(0.25, 4.0);
        // One year is far beyond any sensible playlist interval and keeps `* 60` far from overflow.
        self.playlist_interval_mins = self.playlist_interval_mins.min(60 * 24 * 365);
    }

    /// Writes the config atomically (temp file + rename) so a crash or power loss
    /// mid-write can never leave a truncated config behind.
    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(serialized) = toml::to_string_pretty(self) {
            let tmp = path.with_extension("toml.tmp");
            if fs::write(&tmp, serialized).is_ok() && fs::rename(&tmp, &path).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        }
    }

    pub fn active_media(&self) -> Option<&Path> {
        self.video_path
            .as_deref()
            .or_else(|| self.playlist.first().map(PathBuf::as_path))
    }

    pub fn monitor_video(&self, device: &str) -> Option<&Path> {
        self.monitor_videos
            .iter()
            .find(|entry| entry.device == device)
            .map(|entry| entry.video.as_path())
    }

    pub fn effective_video(&self, device: &str) -> Option<&Path> {
        self.monitor_video(device)
            .or(self.video_path.as_deref())
    }

    pub fn is_monitor_selected(&self, device: &str) -> bool {
        self.selected_monitors
            .iter()
            .any(|selected| selected == device)
    }

    /// First run (or a config from before explicit selection existed): select
    /// every detected monitor once, so an empty list afterwards truly means
    /// "no monitor selected" and unticking works.
    pub fn init_monitor_selection(&mut self, devices: &[String]) {
        if !self.monitors_initialized {
            if self.selected_monitors.is_empty() {
                self.selected_monitors = devices.to_vec();
            }
            self.monitors_initialized = true;
            self.save();
        }
    }

    pub fn set_monitor_selected(&mut self, device: &str, selected: bool) {
        if selected {
            if !self.selected_monitors.iter().any(|current| current == device) {
                self.selected_monitors.push(device.to_string());
            }
        } else {
            self.selected_monitors.retain(|current| current != device);
        }
        self.save();
    }

    pub fn set_monitor_video(&mut self, device: &str, video: PathBuf) {
        if let Some(entry) = self
            .monitor_videos
            .iter_mut()
            .find(|entry| entry.device == device)
        {
            entry.video = video;
        } else {
            self.monitor_videos.push(MonitorVideo {
                device: device.to_string(),
                video,
            });
        }
        self.save();
    }

    pub fn advance_playlist(&mut self) -> Option<PathBuf> {
        if self.playlist.len() < 2 {
            return self.active_media().map(Path::to_path_buf);
        }
        let next_idx = match &self.video_path {
            Some(cur) => self
                .playlist
                .iter()
                .position(|p| p == cur)
                .map(|i| (i + 1) % self.playlist.len())
                .unwrap_or(0),
            None => 1,
        };
        let next = self.playlist[next_idx].clone();
        self.video_path = Some(next.clone());
        self.save();
        Some(next)
    }
}

/// Extensions veilwall is willing to hand to Media Foundation (matches the file picker).
pub const MEDIA_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "wmv", "mkv", "webm", "avi"];

/// Only local, existing video files are opened. A path taken from a hand-edited or
/// tampered config must not be able to make the app touch a network share (UNC paths
/// can trigger an NTLM authentication attempt), a device path, or a non-video file.
pub fn is_allowed_media_path(path: &Path) -> bool {
    media_path_problem(path).is_none()
}

/// Why `path` is refused (short, user-facing), or `None` if it may be opened.
pub fn media_path_problem(path: &Path) -> Option<&'static str> {
    // Resolve symlinks/junctions first: a `.mp4` link that points at a network share
    // must be judged by its real target, not by its local-looking name.
    let resolved = std::fs::canonicalize(path).ok();
    if let Some(real) = resolved.as_deref().filter(|r| r.as_os_str() != path.as_os_str())
        && let Some(reason) = media_path_problem_text(real)
    {
        return Some(reason);
    }
    media_path_problem_text(path)
}

fn media_path_problem_text(path: &Path) -> Option<&'static str> {
    let raw = path.to_string_lossy();
    // `\\server\share`, `\\.\device` and `\\?\UNC\...` are rejected; the plain long-path
    // form `\\?\C:\...` is a local path and stays allowed.
    if raw.starts_with(r"\\") {
        let local_long = raw.strip_prefix(r"\\?\").is_some_and(|rest| {
            let b = rest.as_bytes();
            b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
        });
        if !local_long {
            return Some("network and device paths are not allowed");
        }
    }
    if !path.is_absolute() {
        return Some("the path must be absolute");
    }
    let ext_ok = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.iter().any(|m| m.eq_ignore_ascii_case(e)));
    if !ext_ok {
        return Some("unsupported file type (use mp4, mkv, mov, wmv, webm, avi)");
    }
    if !path.is_file() {
        return Some("the file was not found");
    }
    None
}
pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            None,
            windows::Win32::System::Registry::KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let exists = RegQueryValueExW(hkey, APP_VALUE, None, None, None, None).is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

pub fn set_autostart(enabled: bool) {
    unsafe {
        let mut hkey = Default::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE, &mut hkey).is_err() {
            return;
        }
        if enabled {
            if let Ok(exe) = std::env::current_exe() {
                let cmd = format!("\"{}\"", exe.display());
                let wide = HSTRING::from(cmd);
                let bytes = std::slice::from_raw_parts(
                    wide.as_ptr() as *const u8,
                    (wide.len() + 1) * std::mem::size_of::<u16>(),
                );
                let _ = RegSetValueExW(hkey, APP_VALUE, None, REG_SZ, Some(bytes));
            }
        } else {
            let _ = RegDeleteValueW(hkey, APP_VALUE);
        }
        let _ = RegCloseKey(hkey);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> Config {
        let mut c: Config = toml::from_str(s).expect("valid toml");
        c.sanitize();
        c
    }

    #[test]
    fn defaults_when_file_is_empty() {
        let c = parse("");
        assert!(c.muted && c.seamless_loop);
        assert_eq!(c.playback_rate, 1.0);
        assert!(c.selected_monitors.is_empty());
    }

    #[test]
    fn sanitize_clamps_out_of_range_values() {
        let c = parse("volume = 9.0\nplayback_rate = 100.0\nplaylist_interval_mins = 9223372036854775807");
        assert_eq!(c.volume, 1.0);
        assert_eq!(c.playback_rate, 4.0);
        assert!(c.playlist_interval_mins.checked_mul(60).is_some());
        let c = parse("volume = -3.0\nplayback_rate = 0.0");
        assert_eq!(c.volume, 0.0);
        assert_eq!(c.playback_rate, 0.25);
    }

    #[test]
    fn sanitize_rejects_nan_and_inf() {
        let c = parse("volume = nan\nplayback_rate = inf");
        assert_eq!(c.volume, 0.5);
        assert_eq!(c.playback_rate, 1.0);
    }

    #[test]
    fn malformed_toml_is_an_error_not_a_panic() {
        assert!(toml::from_str::<Config>("volume = [[[").is_err());
        assert!(toml::from_str::<Config>("scale_mode = \"nonsense\"").is_err());
    }

    #[test]
    fn monitor_selection_can_be_emptied() {
        let mut c = Config {
            selected_monitors: vec!["DISPLAY1".into(), "DISPLAY2".into()],
            ..Config::default()
        };
        c.monitors_initialized = true;
        c.selected_monitors.retain(|m| m != "DISPLAY1");
        c.selected_monitors.retain(|m| m != "DISPLAY2");
        // An empty list must stay empty (no "all monitors" fallback).
        let devices = vec!["DISPLAY1".to_string(), "DISPLAY2".to_string()];
        c.init_monitor_selection(&devices);
        assert!(c.selected_monitors.is_empty());
        assert!(!c.is_monitor_selected("DISPLAY1"));
    }

    #[test]
    fn per_monitor_video_overrides_global() {
        let mut c = Config {
            video_path: Some(PathBuf::from("global.mp4")),
            ..Config::default()
        };
        c.monitor_videos.push(MonitorVideo { device: "DISPLAY2".into(), video: PathBuf::from("two.mp4") });
        assert_eq!(c.effective_video("DISPLAY2"), Some(Path::new("two.mp4")));
        assert_eq!(c.effective_video("DISPLAY1"), Some(Path::new("global.mp4")));
    }

    #[test]
    fn media_path_rules() {
        let dir = std::env::temp_dir().join("veilwall_test_media");
        let _ = fs::create_dir_all(&dir);
        let ok = dir.join("clip.MP4");
        let wrong_ext = dir.join("notes.txt");
        let exe = dir.join("evil.exe");
        for f in [&ok, &wrong_ext, &exe] {
            fs::write(f, b"x").unwrap();
        }
        assert!(is_allowed_media_path(&ok), "existing local video is allowed (any case)");
        assert!(!is_allowed_media_path(&wrong_ext));
        assert!(!is_allowed_media_path(&exe));
        assert!(!is_allowed_media_path(&dir.join("missing.mp4")), "must exist");
        assert!(!is_allowed_media_path(&dir), "a folder is not a video");
        assert!(!is_allowed_media_path(Path::new("clip.mp4")), "relative paths are rejected");
        assert!(!is_allowed_media_path(Path::new(r"\\server\share\clip.mp4")), "UNC");
        assert!(!is_allowed_media_path(Path::new(r"\\?\UNC\server\share\clip.mp4")), "UNC long form");
        assert!(!is_allowed_media_path(Path::new(r"\\.\PhysicalDrive0")), "device path");
        let long = format!(r"\\?\{}", ok.display());
        assert!(is_allowed_media_path(Path::new(&long)), "local long-path form");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_advances_and_wraps() {
        let c = Config {
            playlist: vec!["a.mp4".into(), "b.mp4".into(), "c.mp4".into()],
            video_path: Some(PathBuf::from("c.mp4")),
            ..Config::default()
        };
        // advance_playlist() saves to disk; only test the pure index logic here.
        let idx = c.playlist.iter().position(|p| Some(p) == c.video_path.as_ref()).map(|i| (i + 1) % c.playlist.len());
        assert_eq!(idx, Some(0));
    }
}
