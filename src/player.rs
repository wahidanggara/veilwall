use crate::config::ScaleMode;
use std::path::Path;
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Multithread, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory,
    IMFMediaEngineEx, IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_DXGI_MANAGER,     MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_PLAYBACK_HWND, MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MFARGB,
    MFCreateAttributes, MFCreateDXGIDeviceManager, MFVideoNormalizedRect,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};
use windows::core::{BSTR, Error, Interface, Result, implement};

pub const WM_PLAYER_METADATA: u32 = WM_APP + 10;
pub const WM_PLAYER_ENDED: u32 = WM_APP + 11;

#[implement(IMFMediaEngineNotify)]
struct EngineCallback {
    hwnd: usize,
}

impl IMFMediaEngineNotify_Impl for EngineCallback_Impl {
    fn EventNotify(&self, event: u32, _param1: usize, _param2: u32) -> Result<()> {
        match event {
            e if e == MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0 as u32 => {
                // Marshal back to the STA UI thread instead of touching COM state inside MF callback.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(self.hwnd as *mut _)),
                        WM_PLAYER_METADATA,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            e if e == MF_MEDIA_ENGINE_EVENT_ENDED.0 as u32 => {
                // MF's SetLoop(true) can leave a small gap at the loop point.  Post a
                // message so the UI thread can seek back to the start seamlessly.
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(self.hwnd as *mut _)),
                        WM_PLAYER_ENDED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub struct VideoPlayer {
    hwnd: HWND,
    engine: IMFMediaEngine,
    engine_ex: IMFMediaEngineEx,
    width: i32,
    height: i32,
    paused: bool,
    rate: f64,
    scale_mode: ScaleMode,
}

impl VideoPlayer {
    pub fn new(hwnd: HWND, width: i32, height: i32, scale_mode: ScaleMode) -> Result<Self> {
        unsafe {
            let feature_levels = [
                D3D_FEATURE_LEVEL_11_1,
                D3D_FEATURE_LEVEL_11_0,
                D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_10_0,
            ];

            let mut d3d_device: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                None,
            )?;
            let d3d_device = d3d_device.ok_or_else(|| Error::from(E_FAIL))?;

            // Media Foundation accesses the D3D11 device across background decode threads.
            let multithread: ID3D11Multithread = d3d_device.cast()?;
            let _ = multithread.SetMultithreadProtected(true);

            let mut reset_token = 0u32;
            let mut dxgi_manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut dxgi_manager)?;
            let dxgi_manager = dxgi_manager.ok_or_else(|| Error::from(E_FAIL))?;
            dxgi_manager.ResetDevice(&d3d_device, reset_token)?;

            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 4)?;
            let attrs = attrs.ok_or_else(|| Error::from(E_FAIL))?;

            attrs.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &dxgi_manager)?;
            attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, hwnd.0 as usize as u64)?;
            attrs.SetUINT32(
                &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
            )?;

            let callback: IMFMediaEngineNotify = EngineCallback {
                hwnd: hwnd.0 as usize,
            }
            .into();
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &callback)?;

            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &attrs)?;
            let engine_ex: IMFMediaEngineEx = engine.cast()?;

            // Looping is done by the app (see `restart`): MF's own loop, and even its
            // ENDED event, only fire after a ~125 ms freeze on the last frame.
            engine.SetLoop(false)?;
            engine.SetAutoPlay(false)?;

            Ok(Self {
                hwnd,
                engine,
                engine_ex,
                width: width.max(1),
                height: height.max(1),
                paused: false,
                rate: 1.0,
                scale_mode,
            })
        }
    }

    pub fn load_file(&mut self, path: &Path) -> Result<()> {
        // Refuse network/device paths and non-video files before Media Foundation sees them.
        if !crate::config::is_allowed_media_path(path) {
            return Err(Error::from(E_INVALIDARG));
        }
        let uri = path_to_file_uri(path);
        unsafe {
            self.engine.SetSource(&BSTR::from(uri))?;
            self.engine.Load()?;
            let _ = self.engine.SetPlaybackRate(self.rate);
            self.apply_scaling();
            if !self.paused {
                let _ = self.engine.Play();
            }
        }
        Ok(())
    }

    pub fn set_muted(&self, muted: bool) {
        unsafe {
            let _ = self.engine.SetMuted(muted);
        }
    }

    pub fn set_volume(&self, vol: f64) {
        unsafe {
            let _ = self.engine.SetVolume(vol.clamp(0.0, 1.0));
        }
    }

    pub fn set_rate(&mut self, rate: f64) {
        self.rate = rate.clamp(0.25, 4.0);
        unsafe {
            // The default rate survives SetSource/Load; the current rate does not.
            let _ = self.engine.SetDefaultPlaybackRate(self.rate);
            let _ = self.engine.SetPlaybackRate(self.rate);
        }
    }

    /// Milliseconds of wall-clock time until the current video ends.
    pub fn remaining_ms(&self) -> Option<f64> {
        unsafe {
            let dur = self.engine.GetDuration();
            let cur = self.engine.GetCurrentTime();
            if !dur.is_finite() || dur <= 0.0 || !cur.is_finite() {
                return None;
            }
            let rate = self.engine.GetPlaybackRate().clamp(0.25, 4.0);
            Some(((dur - cur) * 1000.0 / rate).max(0.0))
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Seek back to the first frame and keep playing (the loop).
    pub fn restart(&mut self) {
        self.paused = false;
        unsafe {
            let _ = self.engine.SetCurrentTime(0.0);
            let _ = self.engine.Play();
        }
    }

    /// Pause and rewind to the first frame so the player can serve as the standby.
    pub fn rewind_paused(&mut self) {
        self.paused = true;
        unsafe {
            let _ = self.engine.Pause();
            let _ = self.engine.SetCurrentTime(0.0);
        }
    }

    pub fn set_paused(&mut self, pause: bool) {
        if self.paused == pause {
            return;
        }
        self.paused = pause;
        unsafe {
            if pause {
                let _ = self.engine.Pause();
            } else {
                let _ = self.engine.Play();
            }
        }
    }

    pub fn set_scale_mode(&mut self, mode: ScaleMode) {
        self.scale_mode = mode;
        self.apply_scaling();
    }

    pub fn resize(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.apply_scaling();
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn apply_scaling(&self) {
        unsafe {
            let mut vw = 0u32;
            let mut vh = 0u32;
            if self.engine.GetNativeVideoSize(Some(&mut vw), Some(&mut vh)).is_err()
                || vw == 0
                || vh == 0
            {
                return;
            }

            let video_ar = vw as f32 / vh as f32;
            let screen_ar = self.width as f32 / self.height as f32;

            let (src, dst) = match self.scale_mode {
                ScaleMode::Stretch => (
                    MFVideoNormalizedRect {
                        left: 0.0,
                        top: 0.0,
                        right: 1.0,
                        bottom: 1.0,
                    },
                    RECT {
                        left: 0,
                        top: 0,
                        right: self.width,
                        bottom: self.height,
                    },
                ),
                ScaleMode::Fill => {
                    let src = if video_ar > screen_ar {
                        let visible = screen_ar / video_ar;
                        let margin = (1.0 - visible) * 0.5;
                        MFVideoNormalizedRect {
                            left: margin,
                            top: 0.0,
                            right: 1.0 - margin,
                            bottom: 1.0,
                        }
                    } else {
                        let visible = video_ar / screen_ar;
                        let margin = (1.0 - visible) * 0.5;
                        MFVideoNormalizedRect {
                            left: 0.0,
                            top: margin,
                            right: 1.0,
                            bottom: 1.0 - margin,
                        }
                    };
                    (
                        src,
                        RECT {
                            left: 0,
                            top: 0,
                            right: self.width,
                            bottom: self.height,
                        },
                    )
                }
                ScaleMode::Fit => {
                    let (dw, dh) = if video_ar > screen_ar {
                        (self.width, (self.width as f32 / video_ar).round() as i32)
                    } else {
                        ((self.height as f32 * video_ar).round() as i32, self.height)
                    };
                    let dx = (self.width - dw) / 2;
                    let dy = (self.height - dh) / 2;
                    (
                        MFVideoNormalizedRect {
                            left: 0.0,
                            top: 0.0,
                            right: 1.0,
                            bottom: 1.0,
                        },
                        RECT {
                            left: dx,
                            top: dy,
                            right: dx + dw,
                            bottom: dy + dh,
                        },
                    )
                }
            };

            let black = MFARGB {
                rgbBlue: 0,
                rgbGreen: 0,
                rgbRed: 0,
                rgbAlpha: 255,
            };
            let _ = self.engine_ex.UpdateVideoStream(Some(&src), Some(&dst), Some(&black));
        }
    }

    pub fn shutdown(&self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file:///");
    for ch in raw.chars() {
        match ch {
            ' ' => encoded.push_str("%20"),
            '%' => encoded.push_str("%25"),
            '#' => encoded.push_str("%23"),
            '?' => encoded.push_str("%3F"),
            other => encoded.push(other),
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_escapes_reserved_characters() {
        let u = path_to_file_uri(Path::new(r"C:\My Videos\50%#1?.mp4"));
        assert_eq!(u, "file:///C:/My%20Videos/50%25%231%3F.mp4");
    }

    #[test]
    fn uri_cannot_smuggle_a_scheme_or_query() {
        let u = path_to_file_uri(Path::new(r"C:\a?x=http://evil\b#frag.mp4"));
        assert!(u.starts_with("file:///"));
        assert!(!u.contains('?') && !u.contains('#'));
    }
}
