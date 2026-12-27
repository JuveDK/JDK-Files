//! Global middle-mouse trigger for JDK-Files' Taskbar Radial HUD menu.
//!
//! Runs a zero-polling Win32 `WH_MOUSE_LL` hook thread (`rf-radial-trigger`) sleeping on `GetMessageW`
//! (0% idle CPU). Automatically stands down whenever a fullscreen 3D game (e.g. Dota 2) is active in
//! the foreground so in-game middle-click camera controls are never interrupted.

use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};

use rf_core::radial::ScreenRect;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GA_ROOT, GetAncestor, GetClassNameW, GetCursorPos, GetMessageW, HHOOK,
    KillTimer, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SetTimer, SetWindowsHookExW, TranslateMessage,
    UnhookWindowsHookEx, WH_MOUSE_LL, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_QUIT, WM_TIMER, WindowFromPoint,
};

/// How the global Taskbar Radial HUD menu is triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RadialTriggerMode {
    Off = 0,
    /// Instant middle click anywhere outside fullscreen games.
    Direct = 1,
    /// Middle button held for >= 220 ms (preserves quick middle-click tab close / open link).
    Hold = 2,
    /// `Alt + Middle Click`.
    AltMiddle = 3,
}

impl RadialTriggerMode {
    pub fn from_setting(enabled: bool, kind: &str) -> Self {
        if !enabled {
            return Self::Off;
        }
        if kind.eq_ignore_ascii_case("hold") {
            Self::Hold
        } else if kind.eq_ignore_ascii_case("alt") {
            Self::AltMiddle
        } else {
            Self::Direct
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Direct,
            2 => Self::Hold,
            3 => Self::AltMiddle,
            _ => Self::Off,
        }
    }
}

/// Screen coordinates (logical px) + active monitor bounds delivered when the trigger fires.
#[derive(Clone, Copy, Debug)]
pub struct RadialTriggerEvent {
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub screen: ScreenRect,
    pub scale: f32,
}

const HOLD_TIMER_ID: usize = 0x5241;
const HOLD_MS: u32 = 220;

static MODE: AtomicU8 = AtomicU8::new(0);
static HOLD_PENDING: AtomicBool = AtomicBool::new(false);
static SWALLOWED_DOWN: AtomicBool = AtomicBool::new(false);
static HOLD_X: AtomicI32 = AtomicI32::new(0);
static HOLD_Y: AtomicI32 = AtomicI32::new(0);
static HOOK_TID: AtomicU32 = AtomicU32::new(0);
static CALLBACK_TX: OnceLock<Mutex<Option<mpsc::Sender<RadialTriggerEvent>>>> = OnceLock::new();

/// Queries cursor position in physical pixels.
pub fn cursor_pos_px() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    // SAFETY: Standard Win32 cursor query into stack `POINT`.
    unsafe { GetCursorPos(&mut pt).ok()? };
    Some((pt.x, pt.y))
}

/// Returns `(monitor_rect_logical, dpi_scale)` for physical screen coordinates `(x_px, y_px)`.
pub fn monitor_logical_bounds_at(x_px: i32, y_px: i32) -> (ScreenRect, f32) {
    let pt = POINT { x: x_px, y: y_px };
    // SAFETY: Read-only monitor & DPI queries on the monitor nearest to `pt`.
    unsafe {
        let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if mon.is_invalid() {
            return (ScreenRect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        }
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return (ScreenRect::new(0.0, 0.0, 1920.0, 1080.0), 1.0);
        }
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let scale = if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() && dpi_x >= 48 {
            (dpi_x as f32 / 96.0).clamp(0.5, 4.0)
        } else {
            1.0
        };
        let r = mi.rcMonitor;
        let rect = ScreenRect::new(
            r.left as f32 / scale,
            r.top as f32 / scale,
            r.right as f32 / scale,
            r.bottom as f32 / scale,
        );
        (rect, scale)
    }
}

/// Builds a [`RadialTriggerEvent`] from physical cursor coordinates.
pub fn event_from_px(x_px: i32, y_px: i32) -> RadialTriggerEvent {
    let (screen, scale) = monitor_logical_bounds_at(x_px, y_px);
    RadialTriggerEvent {
        cursor_x: x_px as f32 / scale,
        cursor_y: y_px as f32 / scale,
        screen,
        scale,
    }
}

/// Updates the active trigger mode and ensures the hook thread is running when enabled (or stopped when `Off`).
pub fn set_mode(mode: RadialTriggerMode, on_trigger: impl Fn(RadialTriggerEvent) + Send + 'static) {
    MODE.store(mode as u8, Ordering::Release);
    let slot = CALLBACK_TX.get_or_init(|| Mutex::new(None));
    if mode == RadialTriggerMode::Off {
        stop();
        if let Ok(mut g) = slot.lock() {
            *g = None;
        }
        return;
    }

    let (tx, rx) = mpsc::channel::<RadialTriggerEvent>();
    if let Ok(mut g) = slot.lock() {
        *g = Some(tx);
    }

    // Dispatch thread forwards events out of the low-level mouse hook immediately (zero hook stall).
    let _ = std::thread::Builder::new().name("rf-radial-dispatch".into()).spawn(move || {
        while let Ok(ev) = rx.recv() {
            on_trigger(ev);
        }
    });

    if HOOK_TID.load(Ordering::Acquire) != 0 {
        return;
    }

    let _ = std::thread::Builder::new().name("rf-radial-trigger".into()).spawn(move || {
        run_mouse_hook_loop();
    });
}

/// Stops the global middle-mouse hook thread cleanly if running.
pub fn stop() {
    MODE.store(RadialTriggerMode::Off as u8, Ordering::Release);
    HOLD_PENDING.store(false, Ordering::Release);
    SWALLOWED_DOWN.store(false, Ordering::Release);
    let tid = HOOK_TID.swap(0, Ordering::AcqRel);
    if tid != 0 {
        // SAFETY: Posts `WM_QUIT` to our own hook thread to exit its `GetMessageW` loop cleanly.
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

fn run_mouse_hook_loop() {
    // SAFETY: Dedicated Win32 message thread owning `WH_MOUSE_LL`; unhooked before thread exit.
    unsafe {
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        HOOK_TID.store(tid, Ordering::Release);
        let Ok(hook) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(HINSTANCE::default()), 0) else {
            HOOK_TID.store(0, Ordering::Release);
            log::warn!("radial_trigger: SetWindowsHookExW(WH_MOUSE_LL) failed");
            return;
        };
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.wParam.0 == HOLD_TIMER_ID {
                let _ = KillTimer(None, HOLD_TIMER_ID);
                if HOLD_PENDING.swap(false, Ordering::AcqRel)
                    && RadialTriggerMode::from_u8(MODE.load(Ordering::Acquire)) == RadialTriggerMode::Hold
                    && !super::game_timer::is_fullscreen_game_active()
                {
                    let x = HOLD_X.load(Ordering::Acquire);
                    let y = HOLD_Y.load(Ordering::Acquire);
                    emit_trigger(x, y);
                }
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = KillTimer(None, HOLD_TIMER_ID);
        let _ = UnhookWindowsHookEx(hook);
        HOOK_TID.store(0, Ordering::Release);
    }
}

fn emit_trigger(x_px: i32, y_px: i32) {
    if let Some(slot) = CALLBACK_TX.get()
        && let Ok(guard) = slot.try_lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(event_from_px(x_px, y_px));
    }
}

fn is_alt_pressed() -> bool {
    // SAFETY: Read-only keyboard state query.
    unsafe { (GetAsyncKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0 }
}

/// True only for Windows desktop / shell wallpaper surfaces (never for regular app windows).
pub fn is_desktop_surface_class(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    ) || class.eq_ignore_ascii_case("Progman")
        || class.eq_ignore_ascii_case("WorkerW")
        || class.eq_ignore_ascii_case("Shell_TrayWnd")
        || class.eq_ignore_ascii_case("Shell_SecondaryTrayWnd")
}

/// Returns `true` only when `pt` is directly over the desktop background (Windows Explorer
/// desktop or JDK-Files' desktop cover) — never over any application window so apps keep full
/// ownership of their own middle-mouse-button actions.
fn is_cursor_over_desktop(pt: POINT) -> bool {
    // SAFETY: Read-only Win32 window-under-cursor & class-name inspection.
    unsafe {
        let hwnd = WindowFromPoint(pt);
        if hwnd.0.is_null() {
            return true;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let top = if root.0.is_null() { hwnd } else { root };
        let raw = top.0 as isize;
        if crate::desktop::cover::is_cover(raw) || crate::desktop::cover::is_marked_cover(raw) {
            return true;
        }
        let mut buf = [0u16; 128];
        let len = GetClassNameW(top, &mut buf);
        if len <= 0 {
            return false;
        }
        let class = String::from_utf16_lossy(&buf[..len as usize]);
        is_desktop_surface_class(&class)
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: Standard Win32 `WH_MOUSE_LL` callback; fast non-blocking inspection only.
    unsafe {
        if code < 0 {
            return CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam);
        }
        let mode = RadialTriggerMode::from_u8(MODE.load(Ordering::Acquire));
        if mode == RadialTriggerMode::Off {
            return CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam);
        }
        let msg = wparam.0 as u32;
        if msg != WM_MBUTTONDOWN && msg != WM_MBUTTONUP {
            return CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam);
        }
        // Only swallow WM_MBUTTONUP when we actually swallowed its matching WM_MBUTTONDOWN.
        if msg == WM_MBUTTONUP {
            HOLD_PENDING.store(false, Ordering::Release);
            let _ = KillTimer(None, HOLD_TIMER_ID);
            if SWALLOWED_DOWN.swap(false, Ordering::AcqRel) {
                return LRESULT(1);
            }
            return CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam);
        }
        let info = *(lparam.0 as *const MSLLHOOKSTRUCT);
        // Never trigger over fullscreen games or over ANY application window (only on the desktop).
        if super::game_timer::is_fullscreen_game_active() || !is_cursor_over_desktop(info.pt) {
            HOLD_PENDING.store(false, Ordering::Release);
            return CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam);
        }
        match mode {
            RadialTriggerMode::Direct => {
                SWALLOWED_DOWN.store(true, Ordering::Release);
                emit_trigger(info.pt.x, info.pt.y);
                return LRESULT(1);
            }
            RadialTriggerMode::AltMiddle if is_alt_pressed() => {
                SWALLOWED_DOWN.store(true, Ordering::Release);
                emit_trigger(info.pt.x, info.pt.y);
                return LRESULT(1);
            }
            RadialTriggerMode::Hold => {
                HOLD_X.store(info.pt.x, Ordering::Release);
                HOLD_Y.store(info.pt.y, Ordering::Release);
                HOLD_PENDING.store(true, Ordering::Release);
                let _ = SetTimer(Some(HWND::default()), HOLD_TIMER_ID, HOLD_MS, None);
            }
            _ => {}
        }
        CallNextHookEx(Some(HHOOK::default()), code, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_mode_parses_settings_accurately() {
        assert_eq!(RadialTriggerMode::from_setting(false, "direct"), RadialTriggerMode::Off);
        assert_eq!(RadialTriggerMode::from_setting(true, "direct"), RadialTriggerMode::Direct);
        assert_eq!(RadialTriggerMode::from_setting(true, "hold"), RadialTriggerMode::Hold);
        assert_eq!(RadialTriggerMode::from_setting(true, "alt"), RadialTriggerMode::AltMiddle);
        assert_eq!(RadialTriggerMode::from_setting(true, ""), RadialTriggerMode::Direct);
    }

    #[test]
    fn desktop_surface_check_allows_desktop_and_blocks_app_windows() {
        assert!(is_desktop_surface_class("Progman"));
        assert!(is_desktop_surface_class("WorkerW"));
        assert!(is_desktop_surface_class("workerw"));
        assert!(is_desktop_surface_class("Shell_TrayWnd"));
        assert!(!is_desktop_surface_class("Chrome_WidgetWin_1"));
        assert!(!is_desktop_surface_class("OperaWindowClass"));
        assert!(!is_desktop_surface_class("CabinetWClass"));
        assert!(!is_desktop_surface_class("Notepad"));
        assert!(!is_desktop_surface_class("Zed::Window"));
    }
}
