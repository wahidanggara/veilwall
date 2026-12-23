use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, HDC, HMONITOR, MapWindowPoints, MONITORINFOEXW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, HWND_BOTTOM, GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SMTO_NORMAL, SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SendMessageTimeoutW, SetLayeredWindowAttributes, SetParent, SetWindowLongPtrW,
    SetWindowPos, SystemParametersInfoW, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_VISIBLE, GetSystemMetrics, LWA_ALPHA,
};
use windows::core::{BOOL, w};

windows::core::link!(
    "user32.dll"
    "system"
    "GetMonitorInfoW"
    fn GetMonitorInfoWEx(hmonitor: HMONITOR, lpmi: *mut MONITORINFOEXW) -> BOOL
);

#[derive(Debug, Clone)]
pub struct MonitorRect {
    pub handle: HMONITOR,
    pub rect: RECT,
    pub device: String,
}

pub fn monitor_label(monitor: &MonitorRect) -> String {
    let device = normalize_device(&monitor.device);
    let width = monitor.rect.right - monitor.rect.left;
    let height = monitor.rect.bottom - monitor.rect.top;
    format!("{} ({}x{})", if device.is_empty() { "Monitor" } else { &device }, width, height)
}

fn normalize_device(raw: &str) -> String {
    let trimmed = raw.trim_start_matches(['\\', '.']);
    if trimmed.is_empty() {
        raw.to_string()
    } else {
        trimmed.to_string()
    }
}

fn monitor_device(handle: HMONITOR) -> String {
    let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoWEx(handle, &mut info) }.as_bool() {
        let end = info
            .szDevice
            .iter()
            .position(|ch| *ch == 0)
            .unwrap_or(info.szDevice.len());
        let device = normalize_device(&String::from_utf16_lossy(&info.szDevice[..end]));
        if !device.is_empty() {
            return device;
        }
    }
    format!("HMONITOR_{:X}", handle.0 as usize)
}

#[derive(Debug, Clone, Copy)]
pub enum DesktopHost {
    /// Windows 11 24H2 / 25H2+ raised desktop: WorkerW is a child of Progman.
    Raised24H2 {
        progman: HWND,
        shell_view: HWND,
        worker_w: HWND,
    },
    /// Windows 10 / Windows 11 23H2 and earlier: sibling top-level WorkerW.
    Legacy { worker_w: HWND },
}

pub fn enumerate_monitors(span: bool) -> Vec<MonitorRect> {
    if span {
        unsafe {
            let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            return vec![MonitorRect {
                handle: HMONITOR::default(),
                rect: RECT {
                    left: x,
                    top: y,
                    right: x + w,
                    bottom: y + h,
                },
                device: String::new(),
            }];
        }
    }

    let mut monitors: Vec<MonitorRect> = Vec::new();
    unsafe {
        extern "system" fn callback(
            hmon: HMONITOR,
            _hdc: HDC,
            lprect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorRect>) };
            let rect = unsafe { *lprect };
            list.push(MonitorRect {
                handle: hmon,
                rect,
                device: monitor_device(hmon),
            });
            BOOL(1)
        }
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(callback),
            LPARAM(&mut monitors as *mut _ as isize),
        );
    }
    monitors
}

pub fn find_desktop_host() -> Option<DesktopHost> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).ok()?;

        // Instruct Explorer to ensure the desktop WorkerW layer exists.
        let mut _res = 0usize;
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0xD),
            LPARAM(0x1),
            SMTO_NORMAL,
            1000,
            Some(&mut _res),
        );

        // Path A: Windows 11 24H2+ (SHELLDLL_DefView and WorkerW are both children of Progman).
        if let Ok(shell_view) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
            && !shell_view.0.is_null()
            && let Ok(worker_w) = FindWindowExW(Some(progman), None, w!("WorkerW"), None)
            && !worker_w.0.is_null()
        {
            return Some(DesktopHost::Raised24H2 {
                progman,
                shell_view,
                worker_w,
            });
        }

        // Fallback trigger used by older Explorer builds.
        let _ = SendMessageTimeoutW(
            progman,
            0x052C,
            WPARAM(0),
            LPARAM(0),
            SMTO_NORMAL,
            1000,
            Some(&mut _res),
        );

        // Re-check 24H2+ layout once more after fallback message.
        if let Ok(shell_view) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
            && !shell_view.0.is_null()
            && let Ok(worker_w) = FindWindowExW(Some(progman), None, w!("WorkerW"), None)
            && !worker_w.0.is_null()
        {
            return Some(DesktopHost::Raised24H2 {
                progman,
                shell_view,
                worker_w,
            });
        }

        // Path B: Legacy Win10 / Win11 23H2 and earlier.
        let mut found_worker: HWND = HWND::default();
        extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
            unsafe {
                if let Ok(def_view) = FindWindowExW(Some(hwnd), None, w!("SHELLDLL_DefView"), None)
                    && !def_view.0.is_null()
                    && let Ok(worker) = FindWindowExW(None, Some(hwnd), w!("WorkerW"), None)
                    && !worker.0.is_null()
                {
                    let out = &mut *(lparam.0 as *mut HWND);
                    *out = worker;
                    return BOOL(0);
                }
                BOOL(1)
            }
        }
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut found_worker as *mut HWND as isize),
        );

        if !found_worker.0.is_null() {
            Some(DesktopHost::Legacy {
                worker_w: found_worker,
            })
        } else {
            None
        }
    }
}

/// Parents `video_hwnd` behind desktop icons and aligns it to `screen_rect`.
pub fn attach_to_desktop(video_hwnd: HWND, host: DesktopHost, screen_rect: RECT) {
    unsafe {
        let mut style = GetWindowLongPtrW(video_hwnd, GWL_STYLE) as u32;
        style |= (WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN).0;
        SetWindowLongPtrW(video_hwnd, GWL_STYLE, style as isize);

        let mut ex_style = GetWindowLongPtrW(video_hwnd, GWL_EXSTYLE) as u32;
        ex_style |= (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE).0;

        match host {
            DesktopHost::Raised24H2 {
                progman,
                shell_view,
                worker_w,
            } => {
                // Layered + opaque alpha is required for child z-ordering in 24H2 Progman.
                ex_style |= WS_EX_LAYERED.0;
                SetWindowLongPtrW(video_hwnd, GWL_EXSTYLE, ex_style as isize);
                let _ = SetLayeredWindowAttributes(video_hwnd, COLORREF(0), 255, LWA_ALPHA);

                let _ = SetParent(video_hwnd, Some(progman));

                let mut pts = [
                    POINT {
                        x: screen_rect.left,
                        y: screen_rect.top,
                    },
                    POINT {
                        x: screen_rect.right,
                        y: screen_rect.bottom,
                    },
                ];
                MapWindowPoints(None, Some(progman), &mut pts);
                let w = pts[1].x - pts[0].x;
                let h = pts[1].y - pts[0].y;

                // Sandwich: SHELLDLL_DefView -> video_hwnd -> WorkerW.
                let _ = SetWindowPos(
                    video_hwnd,
                    Some(shell_view),
                    pts[0].x,
                    pts[0].y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                // Keep the static wallpaper layer at the very bottom. Re-inserting it
                // right behind *each* new video window would push every earlier video
                // window behind it (hidden) once more than one window exists.
                let _ = SetWindowPos(
                    worker_w,
                    Some(HWND_BOTTOM),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            DesktopHost::Legacy { worker_w } => {
                SetWindowLongPtrW(video_hwnd, GWL_EXSTYLE, ex_style as isize);
                let _ = SetParent(video_hwnd, Some(worker_w));

                let mut pts = [
                    POINT {
                        x: screen_rect.left,
                        y: screen_rect.top,
                    },
                    POINT {
                        x: screen_rect.right,
                        y: screen_rect.bottom,
                    },
                ];
                MapWindowPoints(None, Some(worker_w), &mut pts);
                let w = pts[1].x - pts[0].x;
                let h = pts[1].y - pts[0].y;

                let _ = SetWindowPos(
                    video_hwnd,
                    None,
                    pts[0].x,
                    pts[0].y,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        }
    }
}

/// Forces Windows to repaint the user's static desktop wallpaper cleanly on exit.
pub fn refresh_static_wallpaper() {
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, None, SPIF_SENDCHANGE);
    }
}
