//! Global window-close glass-shatter effect powered by zero-conflict GDI screen capture + Direct3D 11 + DirectComposition.
//!
//! When enabled (`dock_window_shatter`), two lightweight background threads run inside the dock process:
//! 1. **Capture & D3D11 compositor thread (`rf-shatter-dxgi`)**: keeps a 2-slot RAM DIBSection ring buffer
//!    of the primary display via reusable GDI `BitBlt` (~4.5 Hz idle, on-demand on menu/window show, zero
//!    GPU uploads while idle) without holding a DXGI `IDXGIOutputDuplication` handle (avoiding
//!    `E_INVALIDARG 0x80070057` conflicts with HyperGlass's own Desktop Duplication inside the same dock
//!    process), plus a tracked map of real visible top-level windows.
//! 2. **WinEvent hook thread (`rf-shatter-hook`)**: listens to `EVENT_OBJECT_DESTROY` / `EVENT_OBJECT_HIDE`.
//!    When a tracked top-level window closes (not minimized), only the window's exact cropped rectangle is
//!    uploaded to a transient D3D11 texture and played as a 420 ms, vsync-paced 3D glass-shatter animation
//!    on a transparent click-through DirectComposition overlay (`WS_EX_TRANSPARENT`).
//!
//! Zero DWM injection, zero global DLL hooks, zero DXGI contention with HyperGlass, zero idle VRAM uploads.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::{DCompositionCreateDevice, IDCompositionDevice};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmFlush, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32_FLOAT,
    DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice, IDXGIFactory2,
    IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ROP_CODE, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_SHOW, EnumWindows, GWL_EXSTYLE, GWL_STYLE, GetClassNameW,
    GetForegroundWindow, GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, HWND_TOPMOST, IsIconic,
    IsWindowVisible, MSG, OBJID_WINDOW, PM_REMOVE, PeekMessageW, PostThreadMessageW, RegisterClassW,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    ShowWindow, TranslateMessage, WINEVENT_OUTOFCONTEXT, WM_QUIT, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
    WS_POPUP, WS_VISIBLE,
};

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(u_period: u32) -> u32;
    fn timeEndPeriod(u_period: u32) -> u32;
}

/// RAII guard that pins Windows' multimedia timer resolution to 1 ms while the compositor runs,
/// preserving low scheduling/I/O latency for games and animations without letting CPU/GPU sleep deeply.
struct HighResTimerGuard {
    active: bool,
}

impl HighResTimerGuard {
    fn acquire() -> Self {
        // SAFETY: `timeBeginPeriod(1)` is a process-scoped Win32 multimedia timer request paired with `timeEndPeriod(1)` in `Drop`.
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

/// Pure check: whether a window rectangle covers the full monitor bounds (borderless or exclusive fullscreen game).
fn covers_full_monitor(win: RECT, mon: RECT) -> bool {
    win.left <= mon.left + 2
        && win.top <= mon.top + 2
        && win.right >= mon.right - 2
        && win.bottom >= mon.bottom - 2
}

/// Detects whether another process (e.g. Dota 2 or any 3D fullscreen game) is currently running fullscreen in the foreground.
/// Desktop/shell/own-process windows are excluded so normal desktop animations are unaffected.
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
            if matches!(cls, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "RustyfilesShatterOverlay") {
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
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        covers_full_monitor(win_rect, mi.rcMonitor)
    }
}
use windows::core::{BOOL, Interface, PCSTR, w};

use super::layout::Rect;
pub use super::shatter_mesh::ShatterStyle;
use super::shatter_mesh::{self, Shard, ShardVertex};

/// Duration of the glass-shatter / crackle backward disintegration animation (snappy 240 ms to save GPU/CPU cycles).
const ANIM_DUR: f32 = 0.24;
/// Extra transparent padding around the window so tumbling edge shards never clip.
const OVERLAY_PAD: i32 = 28;
/// Minimum normal window dimensions eligible for the glass-shatter effect.
const MIN_WIN_W: i32 = 180;
const MIN_WIN_H: i32 = 120;
/// Minimum menu / popup dimensions eligible for the glass-shatter effect (filters tiny tooltips).
const MIN_MENU_W: i32 = 84;
const MIN_MENU_H: i32 = 44;
/// Maximum simultaneous active shatter animations (handles cascading submenus cleanly).
const MAX_ACTIVE_ANIMS: usize = 5;
/// Shard grid for separated Shatter mode (14 x 9 x 2 = 252 glass shards).
const SHARD_COLS: usize = 14;
const SHARD_ROWS: usize = 9;
/// 3x denser spiderweb fissure grid for intact Crackle mode (24 x 16 x 2 = 768 fractures).
const CRACKLE_COLS: usize = 24;
const CRACKLE_ROWS: usize = 16;

const SHADER_HLSL: &str = r#"
struct VSIn {
    float2 pos   : POSITION;
    float2 uv    : TEXCOORD0;
    float2 bary  : TEXCOORD1;
    float3 tint  : TEXCOORD2;
    float  alpha : TEXCOORD3;
    float  crack : TEXCOORD4;
    float  mode  : TEXCOORD5;
};
struct PSIn {
    float4 pos   : SV_POSITION;
    float2 uv    : TEXCOORD0;
    float2 bary  : TEXCOORD1;
    float3 tint  : TEXCOORD2;
    float  alpha : TEXCOORD3;
    float  crack : TEXCOORD4;
    float  mode  : TEXCOORD5;
};
Texture2D texWin : register(t0);
SamplerState smpLin : register(s0);

PSIn VSMain(VSIn i) {
    PSIn o;
    o.pos   = float4(i.pos, 0.0, 1.0);
    o.uv    = i.uv;
    o.bary  = i.bary;
    o.tint  = i.tint;
    o.alpha = i.alpha;
    o.crack = i.crack;
    o.mode  = i.mode;
    return o;
}

float4 PSMain(PSIn i) : SV_TARGET {
    float4 c = texWin.Sample(smpLin, i.uv);
    float b3 = max(0.0, 1.0 - i.bary.x - i.bary.y);
    float d  = min(i.bary.x, min(i.bary.y, b3));
    float fw = max(fwidth(d), 0.0005);
    float edgePx = d / fw;

    float a = saturate(i.alpha);
    // Realistic glass tint from the live desktop background around the closing window/menu.
    float3 bgReflect = saturate(i.tint * 1.45 + 0.22);
    float3 rgb = lerp(c.rgb, lerp(c.rgb, i.tint, 0.45), (1.0 - a) * 0.35);

    if (i.mode > 0.5) {
        // Crackle mode (3x dense intact fissures): razor-thin luminous hairline cracks + crisp dark refractive bevel.
        float coreLine = 1.0 - smoothstep(0.0, 0.72, edgePx);
        float haloLine = 1.0 - smoothstep(0.0, 1.40, edgePx);
        float darkBevel = smoothstep(0.45, 0.95, edgePx) * (1.0 - smoothstep(0.95, 1.95, edgePx));
        float3 fissureCol = lerp(bgReflect, float3(1.0, 1.0, 1.0), 0.68);
        rgb *= (1.0 - 0.52 * darkBevel * saturate(i.crack));
        rgb = saturate(rgb + fissureCol * (coreLine * 0.98 + haloLine * 0.22) * i.crack);
        // Keep bright fissures slightly more opaque so spiderweb lines sparkle cleanly as the glass fades back.
        a = saturate(a + coreLine * 0.22 * i.crack * a);
    } else {
        // Shatter mode (separated shards): realistic background-tinted hairline glass bevel + crystalline glint.
        float bevel = 1.0 - smoothstep(0.0, 0.95, edgePx);
        float darkEdge = smoothstep(0.60, 1.15, edgePx) * (1.0 - smoothstep(1.15, 1.95, edgePx));
        float3 rimCol = lerp(bgReflect, float3(1.0, 1.0, 1.0), 0.50);
        rgb *= (1.0 - 0.26 * darkEdge * saturate(i.crack));
        rgb = saturate(rgb + rimCol * bevel * 0.62 * i.crack + bgReflect * 0.08 * i.crack);
    }
    return float4(rgb * a, a);
}
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShatterKind {
    Window,
    Menu,
}

#[derive(Clone, Copy)]
struct TrackedWin {
    rect: Rect,
    kind: ShatterKind,
    shown_at: Instant,
    last_seen: Instant,
}

enum HookMsg {
    Shown(isize),
    Closed(isize, bool),
}

struct RunningState {
    stop_flag: Arc<AtomicBool>,
    hook_tid: Arc<Mutex<u32>>,
}

static STATE: Mutex<Option<RunningState>> = Mutex::new(None);
static HOOK_TX: OnceLock<Mutex<Option<mpsc::Sender<HookMsg>>>> = OnceLock::new();
static OVERLAY_CLASS: OnceLock<bool> = OnceLock::new();
static STYLE: AtomicU8 = AtomicU8::new(1);

fn current_style() -> ShatterStyle {
    if STYLE.load(Ordering::Relaxed) == 0 { ShatterStyle::Shatter } else { ShatterStyle::Crackle }
}

/// Sets both enabled state and animation style (`Shatter` separated shards vs `Crackle` 3x intact fissures).
pub fn set_mode(enabled: bool, style: ShatterStyle) {
    STYLE.store(if style == ShatterStyle::Shatter { 0 } else { 1 }, Ordering::Relaxed);
    set_enabled(enabled);
}

/// Starts or stops the global glass-shatter window-close service.
pub fn set_enabled(enabled: bool) {
    if enabled {
        start();
    } else {
        stop();
    }
}

/// Starts the background DXGI duplication + WinEvent hook if not already running.
pub fn start() {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        return;
    }
    let stop_flag = Arc::new(AtomicBool::new(false));
    let hook_tid = Arc::new(Mutex::new(0u32));
    let (tx, rx) = mpsc::channel::<HookMsg>();
    *HOOK_TX.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner()) = Some(tx);

    let sf_dxgi = stop_flag.clone();
    if let Err(e) = std::thread::Builder::new().name("rf-shatter-dxgi".into()).spawn(move || {
        run_dxgi_engine(sf_dxgi, rx);
    }) {
        log::warn!("shatter: DXGI thread failed to start: {e}");
        return;
    }

    let sf_hook = stop_flag.clone();
    let tid_slot = hook_tid.clone();
    if let Err(e) = std::thread::Builder::new().name("rf-shatter-hook".into()).spawn(move || {
        run_hook_loop(sf_hook, tid_slot);
    }) {
        log::warn!("shatter: hook thread failed to start: {e}");
        stop_flag.store(true, Ordering::Release);
        return;
    }

    *guard = Some(RunningState { stop_flag, hook_tid });
    log::info!("shatter: DXGI window-close glass disintegration active");
}

/// Stops both background threads and releases all DXGI/D3D11 resources.
pub fn stop() {
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let Some(st) = state else { return };
    st.stop_flag.store(true, Ordering::Release);
    if let Some(cell) = HOOK_TX.get() {
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    let tid = *st.hook_tid.lock().unwrap_or_else(|e| e.into_inner());
    if tid != 0 {
        // SAFETY: `tid` is our own `rf-shatter-hook` thread's message queue; posting `WM_QUIT` terminates `GetMessageW`.
        let _ = unsafe { PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)) };
    }
    log::info!("shatter: stopped");
}

// ------------------------------------------------------------------ WinEvent hook thread

fn run_hook_loop(stop_flag: Arc<AtomicBool>, tid_slot: Arc<Mutex<u32>>) {
    // SAFETY: `GetCurrentThreadId` and `SetWinEventHook` with `WINEVENT_OUTOFCONTEXT` do not inject DLLs.
    unsafe {
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        *tid_slot.lock().unwrap_or_else(|e| e.into_inner()) = tid;
        let h_show = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_win_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let h_destroy = SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, None, Some(on_win_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let h_hide = SetWinEventHook(EVENT_OBJECT_HIDE, EVENT_OBJECT_HIDE, None, Some(on_win_event), 0, 0, WINEVENT_OUTOFCONTEXT);
        let mut msg = MSG::default();
        while !stop_flag.load(Ordering::Acquire) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        for hook in [h_show, h_destroy, h_hide] {
            if !hook.is_invalid() {
                let _ = UnhookWinEvent(hook);
            }
        }
    }
}

unsafe extern "system" fn on_win_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if hwnd.0.is_null() || id_object != OBJID_WINDOW.0 || id_child != 0 {
        return;
    }
    if let Some(cell) = HOOK_TX.get()
        && let Ok(guard) = cell.try_lock()
        && let Some(tx) = guard.as_ref()
    {
        let msg = if event == EVENT_OBJECT_SHOW {
            HookMsg::Shown(hwnd.0 as isize)
        } else {
            HookMsg::Closed(hwnd.0 as isize, false)
        };
        let _ = tx.send(msg);
    }
}

// ------------------------------------------------------------------ DXGI + D3D11 + DirectComposition engine

struct GpuPipeline {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    dcomp: IDCompositionDevice,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    vbuf: ID3D11Buffer,
}

struct ActiveShatter {
    hwnd: HWND,
    swap: IDXGISwapChain1,
    rtv: ID3D11RenderTargetView,
    srv: ID3D11ShaderResourceView,
    _dcomp_target: windows::Win32::Graphics::DirectComposition::IDCompositionTarget,
    _dcomp_visual: windows::Win32::Graphics::DirectComposition::IDCompositionVisual,
    shards: Vec<Shard>,
    style: ShatterStyle,
    bg_tint: [f32; 3],
    win_w: f32,
    win_h: f32,
    canvas_w: u32,
    canvas_h: u32,
    duration: f32,
    started: Instant,
}

impl Drop for ActiveShatter {
    fn drop(&mut self) {
        if !self.hwnd.0.is_null() {
            // SAFETY: `self.hwnd` is our own overlay window created on this thread.
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

/// 2-slot RAM DIBSection ring buffer: zero D3D11 texture allocations or PCIe uploads while idle.
/// Only the exact cropped rectangle of a closing window/menu is uploaded to GPU at animation spawn time.
struct FrameRing {
    slots: [Option<GdiScreenCapture>; 2],
    stamp: [Option<Instant>; 2],
    idx: usize,
    w: u32,
    h: u32,
    origin: (i32, i32),
}

impl FrameRing {
    fn new() -> Self {
        Self { slots: [None, None], stamp: [None, None], idx: 0, w: 0, h: 0, origin: (0, 0) }
    }

    /// Picks the freshest RAM frame guaranteed to contain the window/menu before it vanished:
    /// prefers `prev` only when `cur` is very recent (< 110 ms) AND `prev` was captured AFTER `shown_at`,
    /// so quickly opened/closed menus never fall back to a pre-open empty desktop frame.
    fn best_pre_close(&self, now: Instant, shown_at: Instant) -> Option<&GdiScreenCapture> {
        let cur = self.idx;
        let prev = 1 - cur;
        let prefer_prev = self.stamp[cur].is_some_and(|ts| now.saturating_duration_since(ts) < Duration::from_millis(110))
            && self.stamp[prev].is_some_and(|pts| pts >= shown_at)
            && self.slots[prev].is_some();
        if prefer_prev {
            return self.slots[prev].as_ref();
        }
        self.slots[cur].as_ref().or(self.slots[prev].as_ref())
    }
}

struct GdiScreenCapture {
    mem_dc: HDC,
    bmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut c_void,
    w: u32,
    h: u32,
}

impl GdiScreenCapture {
    fn new(w: u32, h: u32) -> Option<Self> {
        if w == 0 || h == 0 || w > 16384 || h > 16384 {
            return None;
        }
        // SAFETY: Allocates a top-down 32-bit BGRA DIBSection paired with a memory DC; released in `Drop`.
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(None, screen_dc);
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w as i32,
                    biHeight: -(h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return None;
            };
            let _ = ReleaseDC(None, screen_dc);
            if bmp.is_invalid() || bits.is_null() {
                if !bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                }
                let _ = DeleteDC(mem_dc);
                return None;
            }
            let old_obj = SelectObject(mem_dc, HGDIOBJ(bmp.0));
            Some(Self { mem_dc, bmp, old_obj, bits, w, h })
        }
    }
}

impl Drop for GdiScreenCapture {
    fn drop(&mut self) {
        // SAFETY: Restores original GDI bitmap and frees the DIBSection and compatible DC.
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.old_obj);
                }
                let _ = DeleteDC(self.mem_dc);
            }
            if !self.bmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.bmp.0));
            }
        }
    }
}

fn refresh_game_mode(now: Instant, last_game_check: &mut Instant, game_mode: &mut bool) {
    if now.duration_since(*last_game_check) < Duration::from_millis(500) {
        return;
    }
    let active_game = is_fullscreen_game_active();
    if active_game != *game_mode {
        *game_mode = active_game;
        log::info!(
            "shatter: automatic game mode {} (D3D11 + 1ms timer kept active, BitBlt {})",
            if *game_mode { "ON" } else { "OFF" },
            if *game_mode { "paused" } else { "resumed" }
        );
    }
    *last_game_check = now;
}

fn run_dxgi_engine(stop_flag: Arc<AtomicBool>, rx: mpsc::Receiver<HookMsg>) {
    ensure_overlay_class();
    // Keep 1 ms system timer resolution active while JDK-Files runs (even when Game Mode pauses BitBlt).
    let _timer_guard = HighResTimerGuard::acquire();
    // SAFETY: Raises only this animation compositor thread above normal so background CPU load never starves frames.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    let Some(gpu) = create_gpu_pipeline() else {
        log::warn!("shatter: D3D11/DirectComposition pipeline unavailable");
        return;
    };
    let mut ring = FrameRing::new();
    let mut tracked: HashMap<isize, TrackedWin> = HashMap::new();
    let mut anims: Vec<ActiveShatter> = Vec::new();
    let mut verts: Vec<ShardVertex> = Vec::with_capacity(CRACKLE_COLS * CRACKLE_ROWS * 6);
    let mut high_prio = false;
    let mut game_mode = false;
    let mut pending_msg: Option<HookMsg> = None;

    let mut last_scan = Instant::now() - Duration::from_secs(1);
    let mut last_capture = Instant::now() - Duration::from_secs(1);
    let mut last_game_check = Instant::now() - Duration::from_secs(1);

    while !stop_flag.load(Ordering::Acquire) {
        pump_overlay_messages();

        let now = Instant::now();
        if anims.is_empty() {
            refresh_game_mode(now, &mut last_game_check, &mut game_mode);
        }

        // Automatic Game Mode: when a fullscreen 3D game (e.g. Dota 2) is in the foreground,
        // skip GDI BitBlt & EnumWindows to give 100% of CPU/bus headroom to the game while keeping
        // the 1 ms timer and D3D11 device warm (zero deep sleep).
        if game_mode && anims.is_empty() {
            pending_msg = None;
            while rx.try_recv().is_ok() {}
            std::thread::sleep(Duration::from_millis(120));
            continue;
        }

        // Pause EnumWindows & GDI BitBlt while an animation is actively playing so GPU frames stay locked at vsync.
        if anims.is_empty() {
            if high_prio {
                // SAFETY: Returns priority to above-normal once all animations complete.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
                }
                high_prio = false;
            }
            if now.duration_since(last_scan) >= Duration::from_millis(250) {
                refresh_tracked_windows(&mut tracked, now);
                last_scan = now;
            }
            step_gdi_capture(&mut ring, now, &mut last_capture, false);
        }

        // Process window/menu show & close/hide events from WinEvent hook.
        drain_hook_events(&gpu, pending_msg.take(), &rx, &mut tracked, &mut ring, &mut last_capture, &mut anims);

        // Render active 3D glass-shatter / crackle overlays synced tightly to DWM vsync.
        if !anims.is_empty() {
            if !high_prio {
                // SAFETY: Temporarily elevates priority to HIGHEST during the 420 ms animation for zero frame drops.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                }
                high_prio = true;
            }
            let t_now = Instant::now();
            anims.retain(|a| {
                let elapsed = t_now.saturating_duration_since(a.started).as_secs_f32();
                if elapsed >= a.duration {
                    return false;
                }
                render_shatter_frame(&gpu, a, elapsed, &mut verts)
            });
            // SAFETY: `DwmFlush` synchronises smoothly with the compositor's vsync.
            let _ = unsafe { DwmFlush() };
        } else {
            // Event-driven idle wait: wakes immediately (<1 ms) on window/menu show or close,
            // while waking at most ~25 Hz when the desktop is quiet.
            match rx.recv_timeout(Duration::from_millis(40)) {
                Ok(msg) => pending_msg = Some(msg),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
    }
    anims.clear();
}

// ------------------------------------------------------------------ GPU setup & capture helpers

fn step_gdi_capture(
    ring: &mut FrameRing,
    now: Instant,
    last_capture: &mut Instant,
    force: bool,
) {
    let min_gap = if force { Duration::from_millis(25) } else { Duration::from_millis(220) };
    if now.duration_since(*last_capture) < min_gap {
        return;
    }
    *last_capture = now;
    // SAFETY: Queries primary monitor dimensions in pixels.
    let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN).max(0) as u32, GetSystemMetrics(SM_CYSCREEN).max(0) as u32) };
    if w == 0 || h == 0 {
        return;
    }
    capture_gdi_frame(ring, w, h);
}

fn drain_hook_events(
    gpu: &GpuPipeline,
    first_msg: Option<HookMsg>,
    rx: &mpsc::Receiver<HookMsg>,
    tracked: &mut HashMap<isize, TrackedWin>,
    ring: &mut FrameRing,
    last_capture: &mut Instant,
    anims: &mut Vec<ActiveShatter>,
) {
    let mut saw_show = false;
    let mut next_msg = first_msg.or_else(|| rx.try_recv().ok());
    while let Some(msg) = next_msg {
        match msg {
            HookMsg::Shown(raw_hwnd) => {
                let hwnd = HWND(raw_hwnd as *mut _);
                if let Some((kind, rect)) = inspect_eligible_window(hwnd) {
                    let now = Instant::now();
                    tracked
                        .entry(raw_hwnd)
                        .and_modify(|w| {
                            w.rect = rect;
                            w.kind = kind;
                            w.last_seen = now;
                        })
                        .or_insert(TrackedWin { rect, kind, shown_at: now, last_seen: now });
                    saw_show = true;
                }
            }
            HookMsg::Closed(raw_hwnd, is_menu_end) => {
                let Some(win) = tracked.remove(&raw_hwnd) else {
                    next_msg = rx.try_recv().ok();
                    continue;
                };
                if anims.len() >= MAX_ACTIVE_ANIMS {
                    next_msg = rx.try_recv().ok();
                    continue;
                }
                if !is_menu_end && is_minimized_or_visible(raw_hwnd) {
                    next_msg = rx.try_recv().ok();
                    continue;
                }
                if let Some(cap) = ring.best_pre_close(Instant::now(), win.shown_at) {
                    let bg_tint = sample_bg_tint(cap, win.rect);
                    if let Some(anim) = spawn_shatter(gpu, cap, ring.origin, win.rect, win.kind, current_style(), bg_tint) {
                        anims.push(anim);
                    }
                }
            }
        }
        next_msg = rx.try_recv().ok();
    }
    if saw_show && anims.is_empty() {
        step_gdi_capture(ring, Instant::now(), last_capture, true);
    }
}

fn input_layout_elems() -> [D3D11_INPUT_ELEMENT_DESC; 7] {
    let elem = |name: &'static [u8], idx: u32, fmt, off: u32| D3D11_INPUT_ELEMENT_DESC {
        SemanticName: PCSTR(name.as_ptr()),
        SemanticIndex: idx,
        Format: fmt,
        InputSlot: 0,
        AlignedByteOffset: off,
        InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
        InstanceDataStepRate: 0,
    };
    [
        elem(b"POSITION\0", 0, DXGI_FORMAT_R32G32_FLOAT, 0),
        elem(b"TEXCOORD\0", 0, DXGI_FORMAT_R32G32_FLOAT, 8),
        elem(b"TEXCOORD\0", 1, DXGI_FORMAT_R32G32_FLOAT, 16),
        elem(b"TEXCOORD\0", 2, DXGI_FORMAT_R32G32B32_FLOAT, 24),
        elem(b"TEXCOORD\0", 3, DXGI_FORMAT_R32_FLOAT, 36),
        elem(b"TEXCOORD\0", 4, DXGI_FORMAT_R32_FLOAT, 40),
        elem(b"TEXCOORD\0", 5, DXGI_FORMAT_R32_FLOAT, 44),
    ]
}

fn create_gpu_pipeline() -> Option<GpuPipeline> {
    // SAFETY: Standard D3D11 + DirectComposition initialization with checked COM results.
    unsafe {
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .ok()?;
        let dev = dev?;
        let ctx = ctx?;
        let dxgi_dev: IDXGIDevice = dev.cast().ok()?;
        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&dxgi_dev).ok()?;
        let factory: IDXGIFactory2 = CreateDXGIFactory1().ok()?;

        let vs_blob = compile_hlsl("VSMain", "vs_5_0")?;
        let ps_blob = compile_hlsl("PSMain", "ps_5_0")?;
        let vs_bytes = std::slice::from_raw_parts(vs_blob.GetBufferPointer() as *const u8, vs_blob.GetBufferSize());
        let ps_bytes = std::slice::from_raw_parts(ps_blob.GetBufferPointer() as *const u8, ps_blob.GetBufferSize());

        let mut vs = None;
        dev.CreateVertexShader(vs_bytes, None, Some(&mut vs)).ok()?;
        let mut ps = None;
        dev.CreatePixelShader(ps_bytes, None, Some(&mut ps)).ok()?;

        let elems = input_layout_elems();
        let mut layout = None;
        dev.CreateInputLayout(&elems, vs_bytes, Some(&mut layout)).ok()?;

        let mut sampler = None;
        dev.CreateSamplerState(
            &D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            },
            Some(&mut sampler),
        )
        .ok()?;

        let mut bdesc = D3D11_BLEND_DESC::default();
        bdesc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: BOOL(1),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut blend = None;
        dev.CreateBlendState(&bdesc, Some(&mut blend)).ok()?;

        let mut raster = None;
        dev.CreateRasterizerState(
            &D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                DepthClipEnable: BOOL(1),
                ..Default::default()
            },
            Some(&mut raster),
        )
        .ok()?;

        let max_verts = CRACKLE_COLS * CRACKLE_ROWS * 6;
        let mut vbuf = None;
        dev.CreateBuffer(
            &D3D11_BUFFER_DESC {
                ByteWidth: (max_verts * size_of::<ShardVertex>()) as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_VERTEX_BUFFER.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            },
            None,
            Some(&mut vbuf),
        )
        .ok()?;

        Some(GpuPipeline {
            dev,
            ctx,
            factory,
            dcomp,
            vs: vs?,
            ps: ps?,
            layout: layout?,
            sampler: sampler?,
            blend: blend?,
            raster: raster?,
            vbuf: vbuf?,
        })
    }
}

fn compile_hlsl(entry: &str, target: &str) -> Option<ID3DBlob> {
    let mut blob: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    let e = format!("{entry}\0");
    let t = format!("{target}\0");
    // SAFETY: All pointers reference valid null-terminated UTF-8/ASCII buffers alive across `D3DCompile`.
    let res = unsafe {
        D3DCompile(
            SHADER_HLSL.as_ptr() as *const c_void,
            SHADER_HLSL.len(),
            PCSTR(b"shatter.hlsl\0".as_ptr()),
            None,
            None,
            PCSTR(e.as_ptr()),
            PCSTR(t.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut blob,
            Some(&mut err),
        )
    };
    if let Err(e) = res {
        log::warn!("shatter: HLSL compile error for {entry}: {e}");
        return None;
    }
    blob
}

/// Captures the primary desktop via GDI `BitBlt` into the next RAM DIBSection slot (zero GPU upload in idle).
fn capture_gdi_frame(ring: &mut FrameRing, w: u32, h: u32) {
    if ring.w != w || ring.h != h {
        ring.slots = [None, None];
        ring.stamp = [None, None];
        ring.w = w;
        ring.h = h;
    }
    ring.origin = (0, 0);
    let next = 1 - ring.idx;
    if ring.slots[next].is_none() {
        ring.slots[next] = GdiScreenCapture::new(w, h);
    }
    let Some(cap) = ring.slots[next].as_ref() else { return };
    // SAFETY: `GetDC`/`ReleaseDC` are strictly paired; `cap.mem_dc` owns a valid `cap.w x cap.h` DIBSection.
    let ok = unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return;
        }
        // CAPTUREBLT ensures layered, Acrylic, and DirectComposition popup menus are captured cleanly alongside windows.
        let ok = BitBlt(
            cap.mem_dc,
            0,
            0,
            cap.w as i32,
            cap.h as i32,
            Some(screen_dc),
            0,
            0,
            ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
        )
        .is_ok();
        let _ = ReleaseDC(None, screen_dc);
        ok
    };
    if ok {
        ring.idx = next;
        ring.stamp[next] = Some(Instant::now());
    }
}

/// Samples the average desktop background RGB around `win_rect` from `cap.bits` (BGRA)
/// so glass fissures and bevel reflections match the live background behind the closing window/menu.
fn sample_bg_tint(cap: &GdiScreenCapture, win_rect: Rect) -> [f32; 3] {
    let fallback = [0.55, 0.66, 0.78];
    let Some(total_bytes) = (cap.w as usize)
        .checked_mul(cap.h as usize)
        .and_then(|px| px.checked_mul(4))
        .filter(|&n| n <= isize::MAX as usize)
    else {
        return fallback;
    };
    if cap.bits.is_null() || total_bytes == 0 {
        return fallback;
    }
    // SAFETY: `cap.bits` is a live `cap.w * cap.h * 4` BGRA DIBSection buffer owned by `cap`.
    let buf = unsafe { std::slice::from_raw_parts(cap.bits as *const u8, total_bytes) };
    let (w, h) = (cap.w as i32, cap.h as i32);
    let pad = 18;
    let x0 = (win_rect.left - pad).clamp(0, w - 1);
    let x1 = (win_rect.right + pad).clamp(0, w - 1);
    let y0 = (win_rect.top - pad).clamp(0, h - 1);
    let y1 = (win_rect.bottom + pad).clamp(0, h - 1);
    let mut sum = [0.0f64; 3];
    let mut count = 0u32;
    let mut sample = |x: i32, y: i32| {
        if x < 0 || y < 0 || x >= w || y >= h {
            return;
        }
        let off = ((y as usize) * (cap.w as usize) + (x as usize)) * 4;
        if off + 3 < buf.len() {
            sum[0] += buf[off + 2] as f64;
            sum[1] += buf[off + 1] as f64;
            sum[2] += buf[off] as f64;
            count += 1;
        }
    };
    let step_x = ((x1 - x0) / 16).max(1);
    let step_y = ((y1 - y0) / 16).max(1);
    let mut x = x0;
    while x <= x1 {
        sample(x, y0);
        sample(x, y1);
        x += step_x;
    }
    let mut y = y0;
    while y <= y1 {
        sample(x0, y);
        sample(x1, y);
        y += step_y;
    }
    if count == 0 {
        return fallback;
    }
    let inv = 1.0 / (count as f64 * 255.0);
    [
        (sum[0] * inv).clamp(0.12, 1.0) as f32,
        (sum[1] * inv).clamp(0.12, 1.0) as f32,
        (sum[2] * inv).clamp(0.12, 1.0) as f32,
    ]
}

fn shard_grid_for(style: ShatterStyle) -> (usize, usize) {
    match style {
        ShatterStyle::Shatter => (SHARD_COLS, SHARD_ROWS),
        ShatterStyle::Crackle => (CRACKLE_COLS, CRACKLE_ROWS),
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_shatter(
    gpu: &GpuPipeline,
    cap: &GdiScreenCapture,
    desk_origin: (i32, i32),
    win_rect: Rect,
    kind: ShatterKind,
    style: ShatterStyle,
    bg_tint: [f32; 3],
) -> Option<ActiveShatter> {
    if cap.bits.is_null() {
        return None;
    }
    let desk_w = cap.w;
    let desk_h = cap.h;
    let left = (win_rect.left - desk_origin.0).clamp(0, desk_w as i32);
    let top = (win_rect.top - desk_origin.1).clamp(0, desk_h as i32);
    let right = (win_rect.right - desk_origin.0).clamp(0, desk_w as i32);
    let bottom = (win_rect.bottom - desk_origin.1).clamp(0, desk_h as i32);
    let cw = (right - left) as u32;
    let ch = (bottom - top) as u32;
    let (min_w, min_h) = match kind {
        ShatterKind::Window => (MIN_WIN_W as u32, MIN_WIN_H as u32),
        ShatterKind::Menu => (MIN_MENU_W as u32, MIN_MENU_H as u32),
    };
    if cw < min_w || ch < min_h {
        return None;
    }
    let row_pitch = desk_w.checked_mul(4)?;
    let total_bytes = (desk_h as usize).checked_mul(row_pitch as usize)?;
    let byte_offset = (top as usize)
        .checked_mul(row_pitch as usize)?
        .checked_add((left as usize).checked_mul(4)?)?;
    let end_offset = ((bottom as usize).saturating_sub(1))
        .checked_mul(row_pitch as usize)?
        .checked_add((right as usize).checked_mul(4)?)?;
    if byte_offset >= total_bytes || end_offset > total_bytes {
        return None;
    }

    // SAFETY: Uploads only the cropped `[left..right, top..bottom]` sub-rectangle directly from `cap.bits`
    // into an immutable D3D11 texture, creates a DirectComposition swap chain and click-through overlay window.
    unsafe {
        let init_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: (cap.bits as *const u8).add(byte_offset) as *const c_void,
            SysMemPitch: row_pitch,
            SysMemSlicePitch: 0,
        };
        let mut crop_tex = None;
        gpu.dev
            .CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: cw,
                    Height: ch,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_IMMUTABLE,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                },
                Some(&init_data),
                Some(&mut crop_tex),
            )
            .ok()?;
        let crop_tex = crop_tex?;
        let mut srv = None;
        gpu.dev.CreateShaderResourceView(&crop_tex, None, Some(&mut srv)).ok()?;
        let srv = srv?;

        let canvas_w = cw + (OVERLAY_PAD * 2) as u32;
        let canvas_h = ch + (OVERLAY_PAD * 2) as u32;
        let ox = win_rect.left - OVERLAY_PAD;
        let oy = win_rect.top - OVERLAY_PAD;
        let ex = WS_EX_NOREDIRECTIONBITMAP
            | WS_EX_TRANSPARENT
            | WS_EX_TOPMOST
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW
            | WS_EX_LAYERED;
        let hwnd = CreateWindowExW(
            ex,
            w!("RustyfilesShatterOverlay"),
            w!(""),
            WS_POPUP | WS_VISIBLE,
            ox,
            oy,
            canvas_w as i32,
            canvas_h as i32,
            None,
            None,
            None,
            None,
        )
        .ok()?;
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);

        let swap = gpu
            .factory
            .CreateSwapChainForComposition(
                &gpu.dev,
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: canvas_w,
                    Height: canvas_h,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    Stereo: BOOL(0),
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: 2,
                    Scaling: DXGI_SCALING_STRETCH,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                    AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                    Flags: 0,
                },
                None,
            )
            .ok()?;

        let back: ID3D11Texture2D = swap.GetBuffer(0).ok()?;
        let mut rtv = None;
        gpu.dev.CreateRenderTargetView(&back, None, Some(&mut rtv)).ok()?;
        let rtv = rtv?;

        let visual = gpu.dcomp.CreateVisual().ok()?;
        visual.SetContent(&swap).ok()?;
        let target = gpu.dcomp.CreateTargetForHwnd(hwnd, true).ok()?;
        target.SetRoot(&visual).ok()?;
        gpu.dcomp.Commit().ok()?;

        // Fracture origin near the top-right close button or cursor if inside the window.
        let impact = super::panel::cursor()
            .filter(|&(cx, cy)| cx >= win_rect.left && cx <= win_rect.right && cy >= win_rect.top && cy <= win_rect.bottom)
            .map(|(cx, cy)| ((cx - win_rect.left) as f32 / cw as f32, (cy - win_rect.top) as f32 / ch as f32))
            .unwrap_or((0.5, 0.5));
        let (cols, rows) = shard_grid_for(style);
        let shards = shatter_mesh::generate_shards(cw as f32, ch as f32, cols, rows, impact);
        let duration = ANIM_DUR;

        Some(ActiveShatter {
            hwnd,
            swap,
            rtv,
            srv,
            _dcomp_target: target,
            _dcomp_visual: visual,
            shards,
            style,
            bg_tint,
            win_w: cw as f32,
            win_h: ch as f32,
            canvas_w,
            canvas_h,
            duration,
            started: Instant::now(),
        })
    }
}

fn render_shatter_frame(gpu: &GpuPipeline, a: &ActiveShatter, elapsed: f32, verts: &mut Vec<ShardVertex>) -> bool {
    shatter_mesh::build_frame_vertices(&a.shards, elapsed, a.duration, a.win_w, a.win_h, OVERLAY_PAD as f32, a.style, a.bg_tint, verts);
    // SAFETY: Maps dynamic vertex buffer owned by `gpu`, writes `verts`, draws premultiplied transparent frame, presents.
    unsafe {
        let clear = [0.0f32, 0.0, 0.0, 0.0];
        gpu.ctx.ClearRenderTargetView(&a.rtv, &clear);
        if !verts.is_empty() {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if gpu.ctx.Map(&gpu.vbuf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)).is_ok() {
                std::ptr::copy_nonoverlapping(verts.as_ptr(), mapped.pData as *mut ShardVertex, verts.len());
                gpu.ctx.Unmap(&gpu.vbuf, 0);
            }
            let vp = D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: a.canvas_w as f32,
                Height: a.canvas_h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            gpu.ctx.RSSetViewports(Some(&[vp]));
            gpu.ctx.RSSetState(&gpu.raster);
            gpu.ctx.OMSetRenderTargets(Some(&[Some(a.rtv.clone())]), None);
            gpu.ctx.OMSetBlendState(&gpu.blend, None, 0xFFFF_FFFF);
            gpu.ctx.IASetInputLayout(&gpu.layout);
            gpu.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            let stride = size_of::<ShardVertex>() as u32;
            let offset = 0u32;
            gpu.ctx.IASetVertexBuffers(0, 1, Some(&Some(gpu.vbuf.clone())), Some(&stride), Some(&offset));
            gpu.ctx.VSSetShader(&gpu.vs, None);
            gpu.ctx.PSSetShader(&gpu.ps, None);
            gpu.ctx.PSSetShaderResources(0, Some(&[Some(a.srv.clone())]));
            gpu.ctx.PSSetSamplers(0, Some(&[Some(gpu.sampler.clone())]));
            gpu.ctx.Draw(verts.len() as u32, 0);
        }
        let _ = a.swap.Present(0, DXGI_PRESENT(0));
    }
    !verts.is_empty()
}

// ------------------------------------------------------------------ Window tracking helpers

fn ensure_overlay_class() {
    OVERLAY_CLASS.get_or_init(|| {
        // SAFETY: Registers a minimal Win32 class for our transparent click-through shatter overlays.
        unsafe {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: inst.into(),
                lpszClassName: w!("RustyfilesShatterOverlay"),
                ..Default::default()
            };
            RegisterClassW(&wc) != 0
        }
    });
}

unsafe extern "system" fn overlay_wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: Standard fallback window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn pump_overlay_messages() {
    // SAFETY: Drains pending messages for overlay windows owned by the DXGI thread without blocking.
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn is_minimized_or_visible(raw_hwnd: isize) -> bool {
    let hwnd = HWND(raw_hwnd as *mut _);
    // SAFETY: Read-only Win32 window state query.
    unsafe { IsIconic(hwnd).as_bool() || IsWindowVisible(hwnd).as_bool() }
}

fn refresh_tracked_windows(map: &mut HashMap<isize, TrackedWin>, now: Instant) {
    struct Ctx<'a> {
        map: &'a mut HashMap<isize, TrackedWin>,
        now: Instant,
    }
    unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` points to `Ctx` alive on the stack for the duration of `EnumWindows`.
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx<'_>) };
        if let Some((kind, rect)) = inspect_eligible_window(hwnd) {
            ctx.map
                .entry(hwnd.0 as isize)
                .and_modify(|w| {
                    w.rect = rect;
                    w.kind = kind;
                    w.last_seen = ctx.now;
                })
                .or_insert(TrackedWin { rect, kind, shown_at: ctx.now, last_seen: ctx.now });
        }
        BOOL(1)
    }
    let mut ctx = Ctx { map, now };
    // SAFETY: `EnumWindows` synchronously invokes `enum_cb` with `&mut ctx`.
    let _ = unsafe { EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut Ctx<'_> as isize)) };
    map.retain(|_, w| now.saturating_duration_since(w.last_seen) < Duration::from_millis(900));
}

/// Zero-allocation stack UTF-16 -> ASCII conversion for Win32 class-name matching inside `EnumWindows`.
fn utf16_to_stack_ascii<'a>(units: &[u16], buf: &'a mut [u8; 64]) -> &'a str {
    let n = units.len().min(buf.len());
    for (dst, &u) in buf[..n].iter_mut().zip(&units[..n]) {
        *dst = if u < 0x80 { u as u8 } else { b'?' };
    }
    std::str::from_utf8(&buf[..n]).unwrap_or("")
}

fn is_ignored_class(name: &str) -> bool {
    matches!(
        name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "RustyfilesShatterOverlay"
            | "tooltips_class32"
            | "Tooltip"
            | "SysShadow"
            | "MSCTFIME UI"
            | "IME"
            | "EdgeUiInputWndClass"
    )
}

fn is_known_menu_class(name: &str) -> bool {
    matches!(
        name,
        "#32768" | "PopupHost" | "Xaml_WindowedPopupClass" | "Windows.UI.Core.CoreWindow" | "NotifyIconOverflowWindow"
    )
}

fn inspect_eligible_window(hwnd: HWND) -> Option<(ShatterKind, Rect)> {
    let mut cls_u16 = [0u16; 64];
    // SAFETY: Read-only Win32 queries on enumerated top-level `hwnd`.
    let (style, ex, cls_len) = unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return None;
        }
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        if (style & WS_VISIBLE.0) == 0 {
            return None;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        // Skip click-through overlays, glass helpers, shadows, and our own shatter overlays.
        if (ex & WS_EX_TRANSPARENT.0) != 0 {
            return None;
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, size_of::<u32>() as u32).is_ok() && cloaked != 0 {
            return None;
        }
        let n = GetClassNameW(hwnd, &mut cls_u16) as usize;
        (style, ex, n)
    };
    let mut ascii_buf = [0u8; 64];
    let cls_name = utf16_to_stack_ascii(&cls_u16[..cls_len], &mut ascii_buf);
    if is_ignored_class(cls_name) {
        return None;
    }
    // Windows-only glass shatter: skip all menus, popups, toolwindows, and non-activating surfaces
    // (context menus, radial HUD, dock islands, hover previews, tooltips, floating banners).
    if (ex & WS_EX_NOACTIVATE.0) != 0
        || is_known_menu_class(cls_name)
        || (style & WS_POPUP.0) != 0
        || (ex & WS_EX_TOOLWINDOW.0) != 0
    {
        return None;
    }
    let rect = visible_window_rect(hwnd)?;
    if rect.width() < MIN_WIN_W || rect.height() < MIN_WIN_H {
        return None;
    }
    Some((ShatterKind::Window, rect))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_and_ignored_classes_are_classified_accurately() {
        assert!(is_known_menu_class("#32768"));
        assert!(is_known_menu_class("Xaml_WindowedPopupClass"));
        assert!(is_ignored_class("RustyfilesShatterOverlay"));
        assert!(is_ignored_class("tooltips_class32"));
        assert!(is_ignored_class("SysShadow"));
        assert!(!is_ignored_class("#32768"));
    }

    #[test]
    fn menu_shard_grid_scales_proportionally_within_vertex_budget() {
        assert_eq!(shard_grid_for(ShatterStyle::Shatter), (SHARD_COLS, SHARD_ROWS));
        assert_eq!(shard_grid_for(ShatterStyle::Crackle), (CRACKLE_COLS, CRACKLE_ROWS));
        assert!(CRACKLE_COLS * CRACKLE_ROWS * 2 >= SHARD_COLS * SHARD_ROWS * 2 * 3);
    }

    #[test]
    fn fullscreen_game_rect_detection_distinguishes_fullscreen_from_windowed() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(covers_full_monitor(mon, mon));
        assert!(covers_full_monitor(RECT { left: 0, top: 0, right: 1920, bottom: 1079 }, mon));
        // Maximized desktop window leaving the taskbar/dock work-area strip is NOT a fullscreen game.
        assert!(!covers_full_monitor(RECT { left: -8, top: -8, right: 1928, bottom: 1040 }, mon));
        assert!(!covers_full_monitor(RECT { left: 100, top: 100, right: 1400, bottom: 900 }, mon));
    }

    #[test]
    fn stack_ascii_class_conversion_handles_ascii_and_non_ascii_without_heap() {
        let mut buf = [0u8; 64];
        let units: Vec<u16> = "#32768".encode_utf16().collect();
        assert_eq!(utf16_to_stack_ascii(&units, &mut buf), "#32768");
        let non_ascii: Vec<u16> = "A⚡B".encode_utf16().collect();
        assert_eq!(utf16_to_stack_ascii(&non_ascii, &mut buf), "A?B");
    }
}

fn visible_window_rect(hwnd: HWND) -> Option<Rect> {
    // SAFETY: Reads the DWM extended frame bounds (excluding invisible drop-shadow border) with fallback to `GetWindowRect`.
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut c_void, size_of::<RECT>() as u32).is_err()
            && GetWindowRect(hwnd, &mut r).is_err()
        {
            return None;
        }
        Some(Rect::new(r.left, r.top, r.right, r.bottom))
    }
}
