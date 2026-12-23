#![windows_subsystem = "windows"]

mod config;
mod desktop;
mod governor;
mod player;
mod tray;

use config::{Config, ScaleMode, is_autostart_enabled, set_autostart};
use desktop::{DesktopHost, MonitorRect, attach_to_desktop, enumerate_monitors, find_desktop_host, refresh_static_wallpaper};
use governor::{is_monitor_covered, should_pause_global};
use player::{VideoPlayer, WM_PLAYER_ENDED, WM_PLAYER_METADATA};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tray::*;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, KillTimer, MSG, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos, SWP_NOACTIVATE,
    SWP_NOZORDER, SWP_SHOWWINDOW, TranslateMessage,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_TIMER, WM_WTSSESSION_CHANGE, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};
use windows::core::{HSTRING, w};

const TIMER_GOVERNOR: usize = 1;
const GOVERNOR_INTERVAL_MS: u32 = 500;

/// Restart the video this many ms *before* it ends. Media Foundation freezes on the
/// last frame for ~125 ms before it reports the end of the stream (measured on screen
/// at 60 fps); seeking back to the start just ahead of that tail removes the freeze.
const LOOP_EARLY_MS: f64 = 120.0;
/// With a pre-buffered standby there is no end-of-stream tail to dodge, so swap as late
/// as the 8 ms polling allows: only the last few frames are lost.
const LOOP_EARLY_SEAMLESS_MS: f64 = 0.0;
/// Begin fine-grained polling when a video has less than this left.
const LOOP_ARM_MS: f64 = 1000.0;
/// Never query the engine when the loop point is closer than this: engine calls can
/// block the UI thread for 5-25 ms, which is exactly what must not happen there.
const LOOP_QUIET_MS: f64 = 400.0;
const TIMER_LOOP: usize = 2;
const LOOP_POLL_MS: u32 = 8;

/// How long after a swap the old player is paused and rewound (off-screen, behind the
/// new one). Delayed so the blocking engine calls never land on the loop point itself.
const SWAP_RESET_MS: u64 = 60;

/// Tells the user (tray balloon, once per file) that a video was not loaded and why,
/// instead of silently leaving the wallpaper empty.
fn report_rejected_video(path: &Path) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let reason = config::media_path_problem(path).unwrap_or("Windows could not open this video");
    tray::notify_warning_once(
        &path.to_string_lossy(),
        "veilwall: video not loaded",
        &format!("{name}: {reason}."),
    );
}

struct MonitorSlot {
    info: MonitorRect,
    player: VideoPlayer,
    /// Pre-buffered second player (paused on frame 0, behind `player`).
    standby: Option<VideoPlayer>,
    /// When the player that was just swapped out must be paused and rewound.
    reset_at: Option<Instant>,
    /// Estimated wall-clock moment the video ends. Refreshed from the engine by
    /// `sync_deadline` far from the loop point; near it only this clock is used.
    deadline: Option<Instant>,
    current_video: Option<PathBuf>,
}

impl MonitorSlot {
    fn load(&mut self, path: &Path) -> bool {
        let ok = self.player.load_file(path).is_ok();
        if !ok {
            report_rejected_video(path);
        }
        if ok {
            self.deadline = None;
            self.reset_at = None;
            if let Some(mut sb) = self.standby.take() {
                sb.set_paused(true);
                if sb.load_file(path).is_ok() {
                    self.standby = Some(sb);
                } else {
                    // A standby that failed to load would be raised as a blank window at the
                    // next loop point; drop it and loop with the single-player fallback.
                    sb.shutdown();
                    unsafe {
                        let _ = DestroyWindow(sb.hwnd());
                    }
                }
            }
        }
        ok
    }

    fn players_mut(&mut self) -> impl Iterator<Item = &mut VideoPlayer> {
        std::iter::once(&mut self.player).chain(self.standby.as_mut())
    }

    fn shutdown(self) {
        for p in std::iter::once(&self.player).chain(self.standby.as_ref()) {
            p.shutdown();
            unsafe {
                let _ = DestroyWindow(p.hwnd());
            }
        }
    }

    /// Loop point: bring the pre-buffered standby to the front and play it; the old
    /// player is rewound a moment later. Falls back to a plain seek without a standby.
    fn swap_to_standby(&mut self) {
        let Some(sb) = self.standby.as_mut() else {
            self.player.restart();
            return;
        };
        sb.set_paused(false);
        unsafe {
            // Put the old player directly *below* the standby instead of raising the standby
            // with HWND_TOP: on the Windows 11 24H2 host the videos must stay under the icon
            // layer (SHELLDLL_DefView), and HWND_TOP would lift them above it.
            let _ = SetWindowPos(
                self.player.hwnd(),
                Some(sb.hwnd()),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        std::mem::swap(&mut self.player, sb);
        self.reset_at = Some(Instant::now() + Duration::from_millis(SWAP_RESET_MS));
    }

    /// Runs the delayed pause + rewind of the swapped-out player. True if still pending.
    fn pending_reset(&mut self) -> bool {
        let Some(at) = self.reset_at else {
            return false;
        };
        if Instant::now() < at {
            return true;
        }
        self.reset_at = None;
        if let Some(sb) = self.standby.as_mut() {
            sb.rewind_paused();
        }
        false
    }

    fn remaining_from_clock(&self) -> Option<f64> {
        let now = Instant::now();
        self.deadline.map(|d| {
            if d >= now {
                d.duration_since(now).as_secs_f64() * 1000.0
            } else {
                -(now.duration_since(d).as_secs_f64() * 1000.0)
            }
        })
    }

    /// Governor tick (every 500 ms): re-estimate the loop point from the engine, but
    /// only while it is comfortably far away.
    fn sync_deadline(&mut self) {
        if self.player.is_paused() {
            self.deadline = None;
            return;
        }
        // A deadline that passed without a restart (rate change, stall...) is stale.
        if self.deadline.is_some_and(|d| Instant::now() > d + Duration::from_secs(1)) {
            self.deadline = None;
        }
        if self.remaining_from_clock().is_some_and(|r| r < LOOP_QUIET_MS) {
            return;
        }
        if let Some(remaining) = self.player.remaining_ms() {
            self.deadline = Some(Instant::now() + Duration::from_secs_f64(remaining / 1000.0));
        }
    }

    /// Polled every few ms near the end of a video, using the clock only: restarts the
    /// video just before the end-of-stream tail. Returns true while polling is needed.
    fn tick_loop(&mut self) -> bool {
        let reset_pending = self.pending_reset();
        let Some(remaining) = self.remaining_from_clock() else {
            return reset_pending;
        };
        if self.player.is_paused() {
            return reset_pending;
        }
        let early = if self.standby.is_some() { LOOP_EARLY_SEAMLESS_MS } else { LOOP_EARLY_MS };
        if remaining <= early {
            self.swap_to_standby();
            self.deadline = None;
            return true;
        }
        remaining < LOOP_ARM_MS || reset_pending
    }
}

struct AppState {
    cfg: Config,
    slots: Vec<MonitorSlot>,
    manual_paused: bool,
    session_locked: bool,
    taskbar_created_msg: u32,
    last_playlist_switch: Instant,
    menu_monitor_devices: Vec<String>,
    loop_timer_on: bool,
}

thread_local! {
    static APP: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

impl AppState {
    fn desired_monitors(&self) -> Vec<MonitorRect> {
        if self.cfg.span_monitors {
            return enumerate_monitors(true);
        }

        let monitors = enumerate_monitors(false);
        monitors
            .into_iter()
            .filter(|mon| self.cfg.is_monitor_selected(&mon.device))
            .collect()
    }

    fn create_slot(&self, mon: MonitorRect) -> Option<MonitorSlot> {
        let host = find_desktop_host()?;
        let mut player = self.make_player(&mon, host, self.manual_paused)?;
        let standby = if self.cfg.seamless_loop {
            self.make_player(&mon, host, true)
        } else {
            None
        };
        // The standby was created last, so it sits on top: slide it right below the active
        // player (not HWND_TOP, which would lift the active one above the 24H2 icon layer).
        if let Some(sb) = standby.as_ref() {
            unsafe {
                let _ = SetWindowPos(
                    sb.hwnd(),
                    Some(player.hwnd()),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        player.set_paused(self.manual_paused);

        let mut slot = MonitorSlot {
            info: mon,
            player,
            standby,
            reset_at: None,
            deadline: None,
            current_video: None,
        };
        if let Some(path) = self.cfg.effective_video(&slot.info.device) {
            let path = path.to_path_buf();
            if slot.load(&path) {
                slot.current_video = Some(path);
            }
        }
        Some(slot)
    }

    fn make_player(&self, mon: &MonitorRect, host: DesktopHost, paused: bool) -> Option<VideoPlayer> {
        let w = (mon.rect.right - mon.rect.left).max(1);
        let h = (mon.rect.bottom - mon.rect.top).max(1);
        let hinst = unsafe { GetModuleHandleW(None).unwrap_or_default() };

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("VeilWallWnd"),
                w!(""),
                WS_POPUP,
                mon.rect.left,
                mon.rect.top,
                w,
                h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
        };
        let Ok(hwnd) = hwnd else {
            return None;
        };

        attach_to_desktop(hwnd, host, mon.rect);

        let mut player = match VideoPlayer::new(hwnd, w, h, self.cfg.scale_mode) {
            Ok(player) => player,
            Err(_) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                return None;
            }
        };

        player.set_muted(self.cfg.muted);
        player.set_volume(self.cfg.volume);
        player.set_rate(self.cfg.playback_rate);
        player.set_paused(paused);
        Some(player)
    }

    fn rebuild_monitors(&mut self) {
        self.clear_slots();
        for mon in self.desired_monitors() {
            if let Some(slot) = self.create_slot(mon) {
                self.slots.push(slot);
            }
        }
        self.apply_governor();
    }

    fn apply_monitor_changes(&mut self) {
        if self.cfg.span_monitors {
            self.rebuild_monitors();
            return;
        }

        let desired = self.desired_monitors();

        let stale: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| !desired.iter().any(|mon| mon.device == slot.info.device))
            .map(|(index, _)| index)
            .collect();
        for index in stale.into_iter().rev() {
            self.slots.remove(index).shutdown();
        }

        for mon in desired {
            let w = (mon.rect.right - mon.rect.left).max(1);
            let h = (mon.rect.bottom - mon.rect.top).max(1);
            let video = self.cfg.effective_video(&mon.device).map(Path::to_path_buf);

            if let Some(slot) = self.slots.iter_mut().find(|slot| slot.info.device == mon.device) {
                let moved = slot.info.rect.left != mon.rect.left
                    || slot.info.rect.top != mon.rect.top
                    || slot.info.rect.right != mon.rect.right
                    || slot.info.rect.bottom != mon.rect.bottom;

                if moved {
                    slot.info = mon.clone();
                    for p in slot.players_mut() {
                        unsafe {
                            let _ = SetWindowPos(
                                p.hwnd(),
                                None,
                                mon.rect.left,
                                mon.rect.top,
                                w,
                                h,
                                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                            );
                        }
                        p.resize(w, h);
                    }
                }

                if slot.current_video.as_ref() != video.as_ref() {
                    if let Some(path) = &video {
                        if slot.load(path) {
                            slot.current_video = Some(path.clone());
                        }
                    } else {
                        slot.current_video = None;
                    }
                }
            } else if let Some(slot) = self.create_slot(mon) {
                self.slots.push(slot);
            }
        }

        self.apply_governor();
    }

    /// True while some video is close enough to its loop point to need fine polling.
    fn tick_loops(&mut self) -> bool {
        let mut near_end = false;
        for slot in &mut self.slots {
            near_end |= slot.tick_loop();
        }
        near_end
    }

    fn clear_slots(&mut self) {
        for slot in self.slots.drain(..) {
            slot.shutdown();
        }
    }

    fn load_media_all(&mut self, path: &Path) {
        for slot in &mut self.slots {
            let override_video = self.cfg.monitor_video(&slot.info.device).map(Path::to_path_buf);
            let video = override_video.as_deref().unwrap_or(path);
            if slot.load(video) {
                slot.current_video = Some(video.to_path_buf());
            }
        }
        self.last_playlist_switch = Instant::now();
    }

    fn apply_governor(&mut self) {
        // Optional playlist timer.
        if !self.manual_paused
            && self.cfg.playlist_interval_mins > 0
            && self.cfg.playlist.len() > 1
            && self.last_playlist_switch.elapsed().as_secs()
                >= self.cfg.playlist_interval_mins.saturating_mul(60)
            && let Some(next) = self.cfg.advance_playlist()
        {
            self.load_media_all(&next);
        }

        let global_pause = self.manual_paused || should_pause_global(&self.cfg, self.session_locked);
        for slot in &mut self.slots {
            let covered = !global_pause
                && self.cfg.pause_on_maximized
                && is_monitor_covered(slot.info.handle, slot.info.rect);
            let pause = global_pause || covered;
            slot.player.set_paused(pause);
            slot.sync_deadline();
        }
    }

    /// `picked` is the file chosen in the (modal) file dialog, which the caller runs *outside*
    /// the state borrow; it is only used by the two "choose video" commands.
    fn handle_menu_cmd(&mut self, cmd: usize, picked: Option<PathBuf>) {
        match cmd {
            CMD_PICK_VIDEO => {
                if let Some(path) = picked {
                    self.cfg.video_path = Some(path.clone());
                    if !self.cfg.playlist.contains(&path) {
                        self.cfg.playlist.push(path.clone());
                    }
                    self.cfg.monitor_videos.clear();
                    self.cfg.save();
                    self.load_media_all(&path);
                }
            }
            CMD_NEXT_VIDEO => {
                if let Some(next) = self.cfg.advance_playlist() {
                    self.load_media_all(&next);
                }
            }
            CMD_TOGGLE_PAUSE => {
                self.manual_paused = !self.manual_paused;
                self.apply_governor();
            }
            CMD_TOGGLE_MUTE => {
                self.cfg.muted = !self.cfg.muted;
                self.cfg.save();
                for s in &mut self.slots {
                    for p in s.players_mut() {
                        p.set_muted(self.cfg.muted);
                    }
                }
            }
            CMD_SCALE_FILL | CMD_SCALE_FIT | CMD_SCALE_STRETCH => {
                let mode = match cmd {
                    CMD_SCALE_FIT => ScaleMode::Fit,
                    CMD_SCALE_STRETCH => ScaleMode::Stretch,
                    _ => ScaleMode::Fill,
                };
                self.cfg.scale_mode = mode;
                self.cfg.save();
                for s in &mut self.slots {
                    for p in s.players_mut() {
                        p.set_scale_mode(mode);
                    }
                }
            }
            CMD_SPEED_HALF | CMD_SPEED_ONE | CMD_SPEED_ONE_HALF => {
                let rate = match cmd {
                    CMD_SPEED_HALF => 0.5,
                    CMD_SPEED_ONE_HALF => 1.5,
                    _ => 1.0,
                };
                self.cfg.playback_rate = rate;
                self.cfg.save();
                for s in &mut self.slots {
                    for p in s.players_mut() {
                        p.set_rate(rate);
                    }
                    s.deadline = None;
                }
            }
            CMD_PAUSE_FULLSCREEN => {
                self.cfg.pause_on_fullscreen = !self.cfg.pause_on_fullscreen;
                self.cfg.save();
                self.apply_governor();
            }
            CMD_PAUSE_MAXIMIZED => {
                self.cfg.pause_on_maximized = !self.cfg.pause_on_maximized;
                self.cfg.save();
                self.apply_governor();
            }
            CMD_PAUSE_BATTERY => {
                self.cfg.pause_on_battery = !self.cfg.pause_on_battery;
                self.cfg.save();
                self.apply_governor();
            }
            CMD_SPAN_MONITORS => {
                self.cfg.span_monitors = !self.cfg.span_monitors;
                self.cfg.save();
                self.rebuild_monitors();
            }
            cmd if cmd >= CMD_MONITOR_SHOW_BASE
                && cmd - CMD_MONITOR_SHOW_BASE < self.menu_monitor_devices.len() =>
            {
                let device = self.menu_monitor_devices[cmd - CMD_MONITOR_SHOW_BASE].clone();
                let selected = !self.cfg.is_monitor_selected(&device);
                self.cfg.set_monitor_selected(&device, selected);
                self.apply_monitor_changes();
            }
            cmd if cmd >= CMD_MONITOR_VIDEO_BASE
                && cmd - CMD_MONITOR_VIDEO_BASE < self.menu_monitor_devices.len() =>
            {
                let device = self.menu_monitor_devices[cmd - CMD_MONITOR_VIDEO_BASE].clone();
                if let Some(path) = picked {
                    if !self.cfg.is_monitor_selected(&device) {
                        self.cfg.set_monitor_selected(&device, true);
                    }
                    self.cfg.set_monitor_video(&device, path);
                    self.apply_monitor_changes();
                }
            }
            CMD_AUTOSTART => {
                set_autostart(!is_autostart_enabled());
            }
            CMD_OPEN_CONFIG => {
                self.cfg.save();
                let path = HSTRING::from(Config::config_path().to_string_lossy().as_ref());
                unsafe {
                    ShellExecuteW(None, w!("open"), &path, None, None, windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL);
                }
            }
            CMD_EXIT => unsafe {
                PostQuitMessage(0);
            },
            _ => {}
        }
    }
}

fn pick_video_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("Video Wallpapers", config::MEDIA_EXTENSIONS)
        .pick_file()
}

extern "system" fn video_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_PLAYER_METADATA {
        APP.with(|cell| {
            // try_borrow: a plain borrow() would panic (= abort) if this message is
            // dispatched while a handler up the stack holds the state mutably.
            if let Ok(guard) = cell.try_borrow()
                && let Some(state) = guard.as_ref()
            {
                for slot in &state.slots {
                    if slot.player.hwnd() == hwnd {
                        slot.player.apply_scaling();
                    } else if let Some(sb) = slot.standby.as_ref().filter(|p| p.hwnd() == hwnd) {
                        sb.apply_scaling();
                    }
                }
            }
        });
        return LRESULT(0);
    }
    if msg == WM_PLAYER_ENDED {
        APP.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(state) = guard.as_mut()
            {
                for slot in &mut state.slots {
                    // Safety net: the early restart in `tick_loop` normally loops the
                    // video before it ends. If it was missed (e.g. unknown deadline),
                    // restart from here instead of stopping on the last frame.
                    if slot.player.hwnd() == hwnd {
                        slot.swap_to_standby();
                        slot.deadline = None;
                        break;
                    }
                }
            }
        });
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

extern "system" fn ctrl_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Show the context menu outside the AppState borrow: TrackPopupMenu runs a
    // nested modal loop, and holding a RefMut borrow across it would panic (and
    // with panic=abort kill the whole process) if any re-entrant message such as
    // WM_TIMER or a second tray callback arrives while the menu is open.
    if msg == WM_TRAY_ICON && is_tray_right_click(lparam) {
        let snapshot = APP.with(|cell| {
            let Ok(guard) = cell.try_borrow() else {
                return None;
            };
            guard.as_ref().map(|state| {
                let monitors = enumerate_monitors(false);
                let devices: Vec<String> = monitors.iter().map(|mon| mon.device.clone()).collect();
                (state.cfg.clone(), state.manual_paused, monitors, devices)
            })
        });
        if let Some((cfg, paused, monitors, devices)) = snapshot {
            let n_devices = devices.len();
            APP.with(|cell| {
                let Ok(mut guard) = cell.try_borrow_mut() else {
                    return;
                };
                if let Some(state) = guard.as_mut() {
                    state.menu_monitor_devices = devices;
                }
            });
            let cmd = show_context_menu(hwnd, &cfg, paused, &monitors);
            // File dialogs are modal (they pump messages for as long as they are open), so they
            // must run here with no borrow of the app state held: a held borrow stalls the
            // governor and loop timers and makes the player callbacks fail while it is open.
            let picked = if cmd == CMD_PICK_VIDEO
                || (cmd >= CMD_MONITOR_VIDEO_BASE && cmd - CMD_MONITOR_VIDEO_BASE < n_devices)
            {
                match pick_video_file() {
                    Some(path) => Some(path),
                    None => return LRESULT(0), // dialog cancelled
                }
            } else {
                None
            };
            if cmd != 0 {
                APP.with(|cell| {
                    let Ok(mut guard) = cell.try_borrow_mut() else {
                        return;
                    };
                    if let Some(state) = guard.as_mut() {
                        state.handle_menu_cmd(cmd, picked);
                    }
                });
            }
        }
        return LRESULT(0);
    }

    let mut handled = false;

    APP.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return;
        };
        let Some(state) = guard.as_mut() else {
            return;
        };
        if msg == state.taskbar_created_msg {
            add_tray_icon(hwnd);
            state.rebuild_monitors();
            handled = true;
            return;
        }
        match msg {
            WM_TIMER if wparam.0 == TIMER_GOVERNOR => {
                state.apply_governor();
                // Start fine polling shortly before any video reaches its loop point.
                if !state.loop_timer_on && state.tick_loops() {
                    unsafe {
                        let _ = SetTimer(Some(hwnd), TIMER_LOOP, LOOP_POLL_MS, None);
                    }
                    state.loop_timer_on = true;
                }
                handled = true;
            }
            WM_TIMER if wparam.0 == TIMER_LOOP => {
                if !state.tick_loops() {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_LOOP);
                    }
                    state.loop_timer_on = false;
                }
                handled = true;
            }
            WM_DISPLAYCHANGE => {
                state.rebuild_monitors();
                handled = true;
            }
            WM_WTSSESSION_CHANGE => {
                if wparam.0 == WTS_SESSION_LOCK as usize {
                    state.session_locked = true;
                    state.apply_governor();
                } else if wparam.0 == WTS_SESSION_UNLOCK as usize {
                    state.session_locked = false;
                    state.apply_governor();
                }
                handled = true;
            }
            WM_DESTROY => {
                state.clear_slots();
                handled = true;
            }
            _ => {}
        }
    });

    if handled {
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

fn main() {
    unsafe {
        // Single-instance guard so launching twice never stacks wallpapers.
        let _mutex = CreateMutexW(None, true, w!("Local\\VeilWallSingleInstance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        if CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_err() {
            return;
        }
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            CoUninitialize();
            return;
        }

        let hinst = GetModuleHandleW(None).unwrap_or_default();

        let video_wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(video_wnd_proc),
            hInstance: hinst.into(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: w!("VeilWallWnd"),
            ..Default::default()
        };
        RegisterClassW(&video_wc);

        let ctrl_wc = WNDCLASSW {
            lpfnWndProc: Some(ctrl_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: w!("VeilWallCtrl"),
            ..Default::default()
        };
        RegisterClassW(&ctrl_wc);

        // Top-level (never shown) window, not a message-only window: message-only
        // windows do not receive the TaskbarCreated broadcast and are unreliable
        // owners for Shell_NotifyIcon callbacks, which is why the tray used to
        // stop responding and disappear.
        let ctrl_hwnd = match CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("VeilWallCtrl"),
            w!(""),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        ) {
            Ok(h) => h,
            Err(_) => {
                let _ = MFShutdown();
                CoUninitialize();
                return;
            }
        };

        let _ = WTSRegisterSessionNotification(ctrl_hwnd, NOTIFY_FOR_THIS_SESSION);
        let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        add_tray_icon(ctrl_hwnd);
        let _ = SetTimer(Some(ctrl_hwnd), TIMER_GOVERNOR, GOVERNOR_INTERVAL_MS, None);

        let mut cfg = Config::load();
        let devices: Vec<String> = enumerate_monitors(false)
            .into_iter()
            .map(|mon| mon.device)
            .collect();
        cfg.init_monitor_selection(&devices);

        let mut state = AppState {
            cfg,
            slots: Vec::new(),
            manual_paused: false,
            session_locked: false,
            taskbar_created_msg,
            last_playlist_switch: Instant::now(),
            menu_monitor_devices: Vec::new(),
            loop_timer_on: false,
        };
        state.rebuild_monitors();
        APP.with(|cell| *cell.borrow_mut() = Some(state));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = KillTimer(Some(ctrl_hwnd), TIMER_GOVERNOR);
        let _ = WTSUnRegisterSessionNotification(ctrl_hwnd);
        APP.with(|cell| {
            if let Some(mut state) = cell.borrow_mut().take() {
                state.clear_slots();
            }
        });
        remove_tray_icon(ctrl_hwnd);
        let _ = DestroyWindow(ctrl_hwnd);
        refresh_static_wallpaper();

        let _ = MFShutdown();
        CoUninitialize();
    }
}
