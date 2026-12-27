//! On-demand native-Hz VBlank frame pacer (`DwmFlush` with high-resolution waitable-timer fallback).
//! Sleeps at 0% CPU on a `Condvar` when idle and coalesces frames via a single-in-flight atomic flag.
use crate::util::hwnd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmFlush, DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, GetMonitorInfoW, MonitorFromWindow, DEVMODEW, ENUM_CURRENT_SETTINGS, MONITORINFOEXW, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

// === NATIVE FPS PACER TUNING ===
pub const MIN_REFRESH_HZ: f32 = 30.0;
pub const MAX_REFRESH_HZ: f32 = 240.0;
pub const FALLBACK_REFRESH_HZ: f32 = 60.0;

/// Read the DWM composition refresh rate directly so phase accumulation matches `DwmFlush()`.
fn dwm_hz() -> Option<f32> {
    unsafe {
        let mut info = DWM_TIMING_INFO {
            cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        if DwmGetCompositionTimingInfo(HWND::default(), &mut info).is_ok()
            && info.rateCompose.uiDenominator > 0
            && info.rateCompose.uiNumerator > 0
        {
            let hz = info.rateCompose.uiNumerator as f32 / info.rateCompose.uiDenominator as f32;
            if hz.is_finite() && hz >= MIN_REFRESH_HZ && hz <= MAX_REFRESH_HZ {
                return Some(hz);
            }
        }
        None
    }
}

/// Read the refresh rate of the monitor containing `win_hwnd` (or primary monitor if `None`).
fn monitor_hz(win_hwnd: Option<isize>) -> Option<f32> {
    unsafe {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if let Some(h) = win_hwnd {
            let mon = MonitorFromWindow(hwnd(h), MONITOR_DEFAULTTONEAREST);
            if !mon.is_invalid() {
                let mut mi = MONITORINFOEXW::default();
                mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(mon, (&mut mi.monitorInfo) as *mut _).as_bool()
                    && EnumDisplaySettingsW(windows::core::PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
                    && dm.dmDisplayFrequency >= MIN_REFRESH_HZ as u32
                {
                    return Some((dm.dmDisplayFrequency as f32).clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ));
                }
            }
        }
        if EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut dm).as_bool() && dm.dmDisplayFrequency >= MIN_REFRESH_HZ as u32 {
            return Some((dm.dmDisplayFrequency as f32).clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ));
        }
        None
    }
}

/// Dynamic display refresh rate in Hz (clamped to `[MIN_REFRESH_HZ, MAX_REFRESH_HZ]`).
/// Prefers `DwmGetCompositionTimingInfo` (exact match to `DwmFlush()`), falling back to the bar's monitor.
pub fn display_hz(win_hwnd: Option<isize>) -> f32 {
    dwm_hz()
        .or_else(|| monitor_hz(win_hwnd))
        .unwrap_or(FALLBACK_REFRESH_HZ)
        .clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ)
}

#[inline]
fn phase_tick(phase: &mut f32, native_hz: f32, cap_hz: Option<u32>) -> bool {
    let Some(cap) = cap_hz else {
        *phase = 0.0;
        return true;
    };
    let cap_f = (cap as f32).clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ);
    if cap_f >= native_hz - 0.5 {
        *phase = 0.0;
        return true;
    }
    *phase += cap_f;
    if *phase >= native_hz {
        *phase -= native_hz;
        true
    } else {
        false
    }
}

struct Shared {
    armed: bool,
    stop: bool,
    native_hz: f32,
    cap_hz: Option<u32>,
}

/// On-demand VSync frame pacer with single-in-flight coalescing.
pub struct FramePacer {
    state: Arc<(Mutex<Shared>, Condvar)>,
    pending: Arc<AtomicBool>,
}

impl FramePacer {
    pub fn new(host_hwnd: isize, msg_id: u32, native_hz: f32, cap_hz: Option<u32>) -> Self {
        let state = Arc::new((
            Mutex::new(Shared {
                armed: false,
                stop: false,
                native_hz: native_hz.clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ),
                cap_hz,
            }),
            Condvar::new(),
        ));
        let pending = Arc::new(AtomicBool::new(false));
        let st_bg = state.clone();
        let pend_bg = pending.clone();

        crate::util::thread("pacer", move || {
            let mut phase = 0.0f32;
            let hi_timer = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, 0x001F_0003).ok() };
            let fire = || {
                if !pend_bg.swap(true, Ordering::SeqCst) {
                    unsafe {
                        let _ = PostMessageW(Some(hwnd(host_hwnd)), msg_id, WPARAM(0), LPARAM(0));
                    }
                }
            };
            loop {
                let (native_hz, cap_hz) = {
                    let (mu, cv) = &*st_bg;
                    let mut guard = mu.lock().unwrap();
                    while !guard.armed && !guard.stop {
                        phase = 0.0;
                        guard = cv.wait(guard).unwrap();
                    }
                    if guard.stop {
                        break;
                    }
                    (guard.native_hz, guard.cap_hz)
                };

                if unsafe { DwmFlush() }.is_ok() {
                    if phase_tick(&mut phase, native_hz, cap_hz) {
                        fire();
                    }
                } else {
                    // Fallback for RDP / headless sessions where DwmFlush fails.
                    let hz = cap_hz
                        .map_or(native_hz, |c| (c as f32).min(native_hz))
                        .clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ);
                    let wait_100ns = -((10_000_000.0 / hz).round() as i64).max(10_000);
                    let waited = if let Some(t) = hi_timer {
                        unsafe {
                            if SetWaitableTimer(t, &wait_100ns, 0, None, None, false).is_ok() {
                                WaitForSingleObject(t, INFINITE);
                                true
                            } else {
                                false
                            }
                        }
                    } else {
                        false
                    };
                    if !waited {
                        std::thread::sleep(Duration::from_secs_f32(1.0 / hz));
                    }
                    fire();
                }
            }
            if let Some(t) = hi_timer {
                unsafe {
                    let _ = CloseHandle(t);
                }
            }
        });

        Self { state, pending }
    }

    pub fn set_armed(&self, on: bool) {
        let (mu, cv) = &*self.state;
        let mut guard = mu.lock().unwrap();
        if guard.armed != on {
            guard.armed = on;
            if on {
                cv.notify_one();
            }
        }
    }

    pub fn set_rate(&self, native_hz: f32, cap_hz: Option<u32>) {
        let (mu, _) = &*self.state;
        let mut guard = mu.lock().unwrap();
        guard.native_hz = native_hz.clamp(MIN_REFRESH_HZ, MAX_REFRESH_HZ);
        guard.cap_hz = cap_hz;
    }

    /// Acknowledge receipt of a frame message on the UI thread so the next VBlank can post.
    pub fn ack(&self) {
        self.pending.store(false, Ordering::SeqCst);
    }

    pub fn stop(&self) {
        let (mu, cv) = &*self.state;
        let mut guard = mu.lock().unwrap();
        guard.stop = true;
        guard.armed = false;
        cv.notify_all();
    }
}

impl Drop for FramePacer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_accumulator_paces_cap_cleanly_on_high_hz() {
        let mut phase = 0.0;
        let fired_60 = (0..144).filter(|_| phase_tick(&mut phase, 144.0, Some(60))).count();
        assert_eq!(fired_60, 60);

        phase = 0.0;
        let fired_120 = (0..144).filter(|_| phase_tick(&mut phase, 144.0, Some(120))).count();
        assert_eq!(fired_120, 120);

        phase = 0.0;
        let fired_native = (0..144).filter(|_| phase_tick(&mut phase, 144.0, None)).count();
        assert_eq!(fired_native, 144);
    }

    #[test]
    fn display_hz_returns_clamped_range() {
        let hz = display_hz(None);
        assert!(hz >= MIN_REFRESH_HZ && hz <= MAX_REFRESH_HZ, "unexpected hz: {hz}");
    }
}
