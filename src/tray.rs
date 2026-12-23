use crate::config::{Config, ScaleMode, is_autostart_enabled};
use crate::desktop::{monitor_label, MonitorRect};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetSystemMetrics, HICON,
    IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW, LoadImageW, SM_CXSMICON, SM_CYSMICON,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, PostMessageW, SetForegroundWindow, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TrackPopupMenu, WM_CONTEXTMENU, WM_RBUTTONDBLCLK, WM_RBUTTONUP,
    WM_APP, WM_NULL,
};
use windows::core::{HSTRING, PCWSTR, w};

pub const WM_TRAY_ICON: u32 = WM_APP + 1;
const TRAY_ID: u32 = 1001;

static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// True when the tray callback carried a right-button / context-menu event.
/// The mouse message lives in the low word of lParam; masking keeps this
/// correct for both legacy (v0) and NOTIFYICON_VERSION_4 notifications.
pub fn is_tray_right_click(lparam: LPARAM) -> bool {
    matches!(
        (lparam.0 as u32) & 0xFFFF,
        WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_CONTEXTMENU
    )
}

pub const CMD_PICK_VIDEO: usize = 1;
pub const CMD_NEXT_VIDEO: usize = 2;
pub const CMD_TOGGLE_PAUSE: usize = 3;
pub const CMD_TOGGLE_MUTE: usize = 4;
pub const CMD_SCALE_FILL: usize = 10;
pub const CMD_SCALE_FIT: usize = 11;
pub const CMD_SCALE_STRETCH: usize = 12;
pub const CMD_SPEED_HALF: usize = 20;
pub const CMD_SPEED_ONE: usize = 21;
pub const CMD_SPEED_ONE_HALF: usize = 22;
pub const CMD_PAUSE_FULLSCREEN: usize = 30;
pub const CMD_PAUSE_MAXIMIZED: usize = 31;
pub const CMD_PAUSE_BATTERY: usize = 32;
pub const CMD_SPAN_MONITORS: usize = 33;
pub const CMD_MONITOR_SHOW_BASE: usize = 60;
pub const CMD_MONITOR_VIDEO_BASE: usize = 100;
pub const CMD_AUTOSTART: usize = 34;
pub const CMD_OPEN_CONFIG: usize = 40;
pub const CMD_EXIT: usize = 99;

/// Icon embedded as resource #1 (see build.rs); falls back to the stock icon.
unsafe fn load_app_icon() -> HICON {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        LoadImageW(
            Some(hinst.into()),
            PCWSTR(core::ptr::without_provenance::<u16>(1)), // MAKEINTRESOURCE(1)
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR,
        )
        .map(|h| HICON(h.0))
        .or_else(|_| LoadIconW(None, IDI_APPLICATION))
        .unwrap_or_default()
    }
}

pub fn add_tray_icon(hwnd: HWND) {
    TRAY_OWNER.store(hwnd.0 as isize, Ordering::Relaxed);
    unsafe {
        let mut tip = [0u16; 128];
        let text: Vec<u16> = "veilwall — Your desktop, in motion".encode_utf16().collect();
        tip[..text.len()].copy_from_slice(&text);

        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: load_app_icon(),
            szTip: tip,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

/// Window that owns the tray icon; set once by `add_tray_icon`.
static TRAY_OWNER: AtomicIsize = AtomicIsize::new(0);
/// Notifications already shown this run, so the same problem is reported only once.
static NOTIFIED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn copy_wide<const N: usize>(dst: &mut [u16; N], text: &str) {
    // Keep one slot for the terminating NUL; truncate long text instead of overflowing.
    for (slot, unit) in dst.iter_mut().take(N - 1).zip(text.encode_utf16()) {
        *slot = unit;
    }
}

/// Shows a warning balloon from the tray icon. `key` de-duplicates: the same key is
/// shown at most once per run (display changes and playlist reloads retry loads).
pub fn notify_warning_once(key: &str, title: &str, text: &str) {
    let owner = TRAY_OWNER.load(Ordering::Relaxed);
    if owner == 0 {
        return;
    }
    if let Ok(mut seen) = NOTIFIED.lock() {
        if seen.iter().any(|k| k == key) {
            return;
        }
        seen.push(key.to_string());
    }
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(owner as *mut _),
            uID: TRAY_ID,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_WARNING,
            ..Default::default()
        };
        copy_wide(&mut nid.szInfoTitle, title);
        copy_wide(&mut nid.szInfo, text);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

pub fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

pub fn show_context_menu(
    hwnd: HWND,
    cfg: &Config,
    manual_paused: bool,
    monitors: &[MonitorRect],
) -> usize {
    // TrackPopupMenu runs a nested modal loop. Re-entrant tray events (for
    // example WM_CONTEXTMENU after WM_RBUTTONUP on v4) must not open a second
    // menu, so guard against re-entry here.
    if MENU_OPEN.swap(true, Ordering::Acquire) {
        return 0;
    }
    let result = show_context_menu_inner(hwnd, cfg, manual_paused, monitors);
    MENU_OPEN.store(false, Ordering::Release);
    result
}

fn show_context_menu_inner(
    hwnd: HWND,
    cfg: &Config,
    manual_paused: bool,
    monitors: &[MonitorRect],
) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };

        let check = |cond: bool| if cond { MF_STRING | MF_CHECKED } else { MF_STRING };

        let _ = AppendMenuW(menu, MF_STRING, CMD_PICK_VIDEO, w!("Choose Video..."));
        if cfg.playlist.len() > 1 {
            let _ = AppendMenuW(menu, MF_STRING, CMD_NEXT_VIDEO, w!("Next in Playlist"));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let _ = AppendMenuW(
            menu,
            check(manual_paused),
            CMD_TOGGLE_PAUSE,
            w!("Pause Wallpaper"),
        );
        let _ = AppendMenuW(menu, check(cfg.muted), CMD_TOGGLE_MUTE, w!("Mute Audio"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let _ = AppendMenuW(
            menu,
            check(cfg.scale_mode == ScaleMode::Fill),
            CMD_SCALE_FILL,
            w!("Scale: Fill"),
        );
        let _ = AppendMenuW(
            menu,
            check(cfg.scale_mode == ScaleMode::Fit),
            CMD_SCALE_FIT,
            w!("Scale: Fit"),
        );
        let _ = AppendMenuW(
            menu,
            check(cfg.scale_mode == ScaleMode::Stretch),
            CMD_SCALE_STRETCH,
            w!("Scale: Stretch"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let _ = AppendMenuW(
            menu,
            check((cfg.playback_rate - 0.5).abs() < 0.05),
            CMD_SPEED_HALF,
            w!("Speed: 0.5x"),
        );
        let _ = AppendMenuW(
            menu,
            check((cfg.playback_rate - 1.0).abs() < 0.05),
            CMD_SPEED_ONE,
            w!("Speed: 1.0x"),
        );
        let _ = AppendMenuW(
            menu,
            check((cfg.playback_rate - 1.5).abs() < 0.05),
            CMD_SPEED_ONE_HALF,
            w!("Speed: 1.5x"),
        );

        if !cfg.span_monitors {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            for (index, mon) in monitors.iter().enumerate() {
                let label = HSTRING::from(format!("Show {}", monitor_label(mon)));
                let flags = if cfg.is_monitor_selected(&mon.device) {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(menu, flags, CMD_MONITOR_SHOW_BASE + index, &label);
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            for (index, mon) in monitors.iter().enumerate() {
                let video = cfg
                    .effective_video(&mon.device)
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "No video".to_string());
                let label = HSTRING::from(format!(
                    "{} — {} (click to change video)",
                    monitor_label(mon),
                    video
                ));
                let _ = AppendMenuW(menu, MF_STRING, CMD_MONITOR_VIDEO_BASE + index, &label);
            }

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }

        let _ = AppendMenuW(
            menu,
            check(cfg.pause_on_fullscreen),
            CMD_PAUSE_FULLSCREEN,
            w!("Auto-Pause: Fullscreen"),
        );
        let _ = AppendMenuW(
            menu,
            check(cfg.pause_on_maximized),
            CMD_PAUSE_MAXIMIZED,
            w!("Auto-Pause: Maximized"),
        );
        let _ = AppendMenuW(
            menu,
            check(cfg.pause_on_battery),
            CMD_PAUSE_BATTERY,
            w!("Auto-Pause: Battery"),
        );
        let _ = AppendMenuW(
            menu,
            check(cfg.span_monitors),
            CMD_SPAN_MONITORS,
            w!("Span Across Monitors"),
        );
        let _ = AppendMenuW(
            menu,
            check(is_autostart_enabled()),
            CMD_AUTOSTART,
            w!("Start with Windows"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_CONFIG, w!("Open Config File"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Exit"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Classic Win32 requirement so clicking outside the popup closes it cleanly.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_BOTTOMALIGN | TPM_LEFTALIGN,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        cmd.0 as usize
    }
}
