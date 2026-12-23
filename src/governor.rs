use crate::config::Config;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowPlacement, GetWindowRect, IsIconic, IsWindowVisible,
    SW_SHOWMAXIMIZED, WINDOWPLACEMENT,
};
use windows::core::BOOL;

pub fn should_pause_global(cfg: &Config, session_locked: bool) -> bool {
    if session_locked {
        return true;
    }

    unsafe {
        if cfg.pause_on_battery || cfg.pause_on_battery_saver {
            let mut power = SYSTEM_POWER_STATUS::default();
            if GetSystemPowerStatus(&mut power).is_ok() {
                if cfg.pause_on_battery && power.ACLineStatus == 0 {
                    return true;
                }
                if cfg.pause_on_battery_saver && power.SystemStatusFlag == 1 {
                    return true;
                }
            }
        }

        if cfg.pause_on_fullscreen
            && let Ok(state) = SHQueryUserNotificationState()
            && (state == QUNS_RUNNING_D3D_FULL_SCREEN
                || state == QUNS_BUSY
                || state == QUNS_PRESENTATION_MODE)
        {
            return true;
        }
    }

    false
}

/// Checks whether a maximized or fullscreen non-shell window covers `monitor`.
pub fn is_monitor_covered(monitor: HMONITOR, monitor_rect: RECT) -> bool {
    if monitor.0.is_null() {
        return false;
    }

    struct Ctx {
        target: HMONITOR,
        rect: RECT,
        covered: bool,
    }

    let mut ctx = Ctx {
        target: monitor,
        rect: monitor_rect,
        covered: false,
    };

    unsafe {
        extern "system" fn check(hwnd: HWND, lparam: LPARAM) -> BOOL {
            unsafe {
                let ctx = &mut *(lparam.0 as *mut Ctx);
                if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                    return BOOL(1);
                }

                // Cloaked windows are "visible" per IsWindowVisible but hidden by the
                // shell (UWP background hosts such as "Microsoft Text Input Application",
                // windows on other virtual desktops). They often span a whole monitor and
                // must never count as covering it.
                let mut cloaked = 0u32;
                if DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    &mut cloaked as *mut u32 as *mut core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                )
                .is_ok()
                    && cloaked != 0
                {
                    return BOOL(1);
                }

                let mut buf = [0u16; 64];
                let len = GetClassNameW(hwnd, &mut buf);
                let class = String::from_utf16_lossy(&buf[..len as usize]);
                if matches!(
                    class.as_str(),
                    "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "VeilWallWnd"
                ) {
                    return BOOL(1);
                }

                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                if mon != ctx.target {
                    return BOOL(1);
                }

                let mut wp = WINDOWPLACEMENT {
                    length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                    ..Default::default()
                };
                if GetWindowPlacement(hwnd, &mut wp).is_ok()
                    && wp.showCmd == SW_SHOWMAXIMIZED.0 as u32
                {
                    ctx.covered = true;
                    return BOOL(0);
                }

                let mut r = RECT::default();
                if GetWindowRect(hwnd, &mut r).is_ok()
                    && r.left <= ctx.rect.left
                    && r.top <= ctx.rect.top
                    && r.right >= ctx.rect.right
                    && r.bottom >= ctx.rect.bottom
                {
                    ctx.covered = true;
                    return BOOL(0);
                }

                BOOL(1)
            }
        }
        let _ = EnumWindows(Some(check), LPARAM(&mut ctx as *mut _ as isize));
    }

    ctx.covered
}
