//! High-resolution 1 ms system timer guard and fullscreen-game detector.
//!
//! Keeps Windows' scheduler at 1 ms resolution while the Dock runs (improving desktop & game
//! responsiveness without letting CPU/GPU drop into deep-sleep jitter) and lets global hooks
//! stay out of the way of fullscreen 3D games such as Dota 2.

use std::sync::Mutex;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
};

struct HighResTimerGuard {
    active: bool,
}

impl HighResTimerGuard {
    fn acquire() -> Self {
        // SAFETY: Standard WinMM call paired with `timeEndPeriod(1)` in `Drop`.
        let ok = unsafe { timeBeginPeriod(1) == 0 };
        Self { active: ok }
    }
}

impl Drop for HighResTimerGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Matches the exact `timeBeginPeriod(1)` acquired in `HighResTimerGuard::acquire`.
            unsafe {
                let _ = timeEndPeriod(1);
            }
        }
    }
}

static TIMER_GUARD: Mutex<Option<HighResTimerGuard>> = Mutex::new(None);

/// Enables or releases Windows' 1 ms system timer resolution via RAII (`timeBeginPeriod(1)` / `timeEndPeriod(1)`).
pub fn set_high_res_timer(on: bool) {
    let mut slot = TIMER_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    if on {
        if slot.is_none() {
            *slot = Some(HighResTimerGuard::acquire());
        }
    } else {
        *slot = None;
    }
}

fn utf16_to_stack_ascii<'a>(src: &[u16], buf: &'a mut [u8; 64]) -> &'a str {
    let n = src.len().min(buf.len());
    for i in 0..n {
        let c = src[i];
        buf[i] = if c < 128 { c as u8 } else { b'?' };
    }
    std::str::from_utf8(&buf[..n]).unwrap_or("")
}

/// Pure check: whether a window rectangle covers the full monitor bounds (borderless or exclusive fullscreen game).
fn covers_full_monitor(win: RECT, mon: RECT) -> bool {
    win.left <= mon.left + 2
        && win.top <= mon.top + 2
        && win.right >= mon.right - 2
        && win.bottom >= mon.bottom - 2
}

/// Detects whether another process (e.g. Dota 2 or any 3D fullscreen game) is currently running fullscreen in the foreground.
/// Desktop/shell/own-process windows are excluded.
pub(crate) fn is_fullscreen_game_active() -> bool {
    // SAFETY: Standard Win32 read-only queries on the foreground window handle.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let mut cls_buf = [0u16; 64];
        let len = GetClassNameW(fg, &mut cls_buf) as usize;
        if len > 0 {
            let mut ascii = [0u8; 64];
            let cls = utf16_to_stack_ascii(&cls_buf[..len], &mut ascii);
            if matches!(cls, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
                return false;
            }
        }
        let mut win_rect = RECT::default();
        if GetWindowRect(fg, &mut win_rect).is_err() {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if mon.is_invalid() {
            return false;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        covers_full_monitor(win_rect, mi.rcMonitor)
    }
}

#[cfg(test)]
mod tests {
    use super::covers_full_monitor;
    use windows::Win32::Foundation::RECT;

    #[test]
    fn covers_full_monitor_matches_fullscreen_and_rejects_windowed() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(covers_full_monitor(mon, mon));
        assert!(covers_full_monitor(RECT { left: -1, top: 0, right: 1920, bottom: 1081 }, mon));
        assert!(!covers_full_monitor(RECT { left: 0, top: 0, right: 1920, bottom: 1040 }, mon));
        assert!(!covers_full_monitor(RECT { left: 100, top: 100, right: 1280, bottom: 720 }, mon));
    }
}
