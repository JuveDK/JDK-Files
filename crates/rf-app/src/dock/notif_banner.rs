//! Floating, draggable, magnetically edge-snapping multi-banner notification system owned by JDK-Files' dock.
//!
//! Features:
//! 1. **Immediate simultaneous stacking (zero waiting):** incoming notifications appear immediately
//!    alongside active ones (up to [`banner_snap::MAX_VISIBLE_BANNERS`], capped at 24% screen coverage).
//!    - Anchored on `Left` / `Right`: new banners stack directly **below** the previous one (or upward
//!      when anchored near the bottom corner).
//!    - Anchored on `Top` / `Bottom`: new banners spread along the edge and wrap cleanly around the
//!      corners down/up the side edges without encroaching on the centre of the screen.
//! 2. **Variable content-fitted size:** width (`368–460 px`) and height (`108–480 px`) adapt dynamically
//!    to wrapped uppercase titles, emojis, full message bodies, and protocol action buttons.
//! 3. **Guaranteed notification chime:** reads the user's configured `Notification.Default` WAV from
//!    the Windows Registry so arrivals are heard reliably even while Focus Assist (`PriorityOnly`)
//!    mutes Windows' native right-side banners.
//! 4. **Free `Alt` + left-click drag & magnetic edge snap** persisted in `settings.toml`.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_win::apps::App as AppEntry;
use rf_win::dock::banner_snap::{self, BannerAnchor, BannerEdge, MAX_VISIBLE_BANNERS};
use rf_win::dock::lang_hint as monitor_lookup;
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;
use rf_win::dock::startapps;
use rf_win::toasts::banner::{self, BannerEvent, BannerWatch, IncomingBanner};
use rf_win::toasts::xml_actions::ToastAction;

use super::host;
use super::look::{self, Tint};
use super::popup_win;
use crate::t;

/// Variable logical width range of each floating banner so long titles & messages fit comfortably.
const BANNER_MIN_W: f32 = 368.0;
const BANNER_MAX_W: f32 = 460.0;
const HEADER_H: f32 = 24.0;
const TITLE_LINE_H: f32 = 21.0;
const BODY_LINE_H: f32 = 19.0;
const ACTIONS_H: f32 = 34.0;
const HINT_H: f32 = 22.0;
const SOUND_DEBOUNCE: Duration = Duration::from_millis(450);

/// How long each banner stays visible independently before auto-dismissing (paused on hover or drag).
const AUTO_HIDE: Duration = Duration::from_millis(6_200);
/// Brief stay after dropping a dragged banner into its new magnetic edge.
const POST_SNAP_HOLD: Duration = Duration::from_millis(3_500);
/// Drag poll interval (~120 Hz for silky movement).
const DRAG_TICK: Duration = Duration::from_millis(8);
/// Frame delay so the first paint completes before `show_at`.
const PAINT_WAIT: Duration = Duration::from_millis(16);

/// How often the zero-COM WNF watchdog checks if Windows Focus Assist drifted back to Unrestricted
/// (e.g. after exiting a fullscreen game or video recorder) while JDK-Files owns the banners.
const MUTE_GUARD_TICK: Duration = Duration::from_secs(3);

struct PoolSlot {
    handle: WindowHandle<BannerView>,
    hwnd: isize,
    in_use: bool,
}

struct ActiveBanner {
    slot: usize,
    item: IncomingBanner,
    size_logical: (f32, f32),
    rect: Rect,
    seq: u64,
    hovered: bool,
}

struct BannerHost {
    on: bool,
    mute_windows: bool,
    /// User-toggled "Do not disturb" for JDK-Files' own banners (hides our banners & sounds while
    /// keeping Windows' native banners silenced so disabling DND never causes duplicate banners).
    user_dnd: bool,
    /// WinRT `UserNotificationListener` access state: `None` = starting up (do not unmute Windows),
    /// `Some(true)` = granted, `Some(false)` = denied/unavailable.
    access_state: Option<bool>,
    /// Whether we currently have Windows native banners strictly muted (`AlarmsOnly`).
    currently_muted: bool,
    /// Exact Windows Quiet Hours profile captured before we muted it (restored on disable/shutdown).
    prev_windows_profile: Option<String>,
    /// Periodic WNF watchdog task keeping Windows from silently reverting to `Unrestricted`.
    _mute_guard: Option<Task<()>>,
    watch: Option<BannerWatch>,
    /// Reusable pool of up to `MAX_VISIBLE_BANNERS` hidden popup windows allocated lazily on demand.
    pool: Vec<PoolSlot>,
    /// Currently visible banners arranged along the screen perimeter (index 0 = anchor banner).
    visible: Vec<ActiveBanner>,
    /// Overflow queue used only when `MAX_VISIBLE_BANNERS` or the 24% screen-coverage budget is full.
    queue: VecDeque<IncomingBanner>,
    scale: f32,
    work: Rect,
    next_seq: u64,
    dragging_slot: Option<usize>,
    last_sound_at: Option<Instant>,
    demo_id: u32,
    tx: futures::channel::mpsc::UnboundedSender<BannerEvent>,
}

impl Global for BannerHost {}

/// Starts the floating banner subsystem if enabled in settings.
pub fn start(cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<BannerEvent>();
        cx.set_global(BannerHost {
            on: false,
            mute_windows: false,
            user_dnd: false,
            access_state: None,
            currently_muted: false,
            prev_windows_profile: None,
            _mute_guard: None,
            watch: None,
            pool: Vec::new(),
            visible: Vec::new(),
            queue: VecDeque::new(),
            scale: 1.0,
            work: Rect::from_xywh(0, 0, 1920, 1040),
            next_seq: 1,
            dragging_slot: None,
            last_sound_at: None,
            demo_id: u32::MAX,
            tx,
        });
        cx.spawn(async move |cx| {
            while let Some(ev) = rx.next().await {
                cx.update(|cx| on_event(ev, cx));
            }
        })
        .detach();
    }
    on_settings(cx);
}

/// Applies settings changes (`dock_own_notifications`, `dock_notif_banners`, `dock_notif_mute_windows`).
pub fn on_settings(cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        return;
    }
    let (want_on, want_mute) = cx
        .try_global::<crate::settings::Settings>()
        .map_or((true, true), |s| (s.dock_own_notifications && s.dock_notif_banners, s.dock_notif_mute_windows));

    let (was_on, access_state) = {
        let h = cx.global::<BannerHost>();
        (h.on, h.access_state)
    };

    if want_on != was_on {
        if want_on {
            let tx = cx.global::<BannerHost>().tx.clone();
            let watch = banner::start(move |ev| {
                let _ = tx.unbounded_send(ev);
            });
            let h = cx.global_mut::<BannerHost>();
            h.on = true;
            h.access_state = None;
            h.watch = Some(watch);
            log::info!("notifications (banner): multi-banner perimeter system started");
        } else {
            {
                let h = cx.global_mut::<BannerHost>();
                h.on = false;
                h.access_state = None;
                h.user_dnd = false;
                h.watch = None;
                h.queue.clear();
            }
            hide_all_windows(cx);
            log::info!("notifications (banner): multi-banner perimeter system stopped");
        }
    }

    cx.global_mut::<BannerHost>().mute_windows = want_mute;
    // While starting up (`access_state.is_none()`), avoid spuriously re-enabling Windows banners
    // before `BannerEvent::Access` arrives (which raced with muting and left Windows Unrestricted).
    if want_on && want_mute && access_state.is_none() {
        return;
    }
    let should_mute = want_on && want_mute && access_state == Some(true);
    sync_windows_mute(should_mute, cx);
}

/// Whether JDK-Files is currently managing and silencing Windows' native notification banners.
pub fn is_muting_windows(cx: &App) -> bool {
    cx.try_global::<BannerHost>().is_some_and(|h| h.on && h.mute_windows && h.currently_muted)
}

/// Whether JDK-Files' own floating banners are paused ("Do not disturb").
pub fn is_user_dnd(cx: &App) -> bool {
    cx.try_global::<BannerHost>().is_some_and(|h| h.user_dnd)
}

/// Toggles JDK-Files' own "Do not disturb" without re-enabling duplicate Windows native banners.
pub fn toggle_user_dnd(cx: &mut App) -> bool {
    if !cx.has_global::<BannerHost>() {
        return false;
    }
    let now_dnd = {
        let h = cx.global_mut::<BannerHost>();
        h.user_dnd = !h.user_dnd;
        if h.user_dnd {
            h.queue.clear();
        }
        h.user_dnd
    };
    if now_dnd {
        hide_all_windows(cx);
    }
    now_dnd
}

/// Displays a live local test banner immediately (clicking multiple times stacks additional banners
/// live so you can test side stacking, perimeter wrapping, variable sizing, sound, and `Alt + drag`).
pub fn show_test_banner(cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        start(cx);
    }
    let (id, count) = {
        let h = cx.global_mut::<BannerHost>();
        let id = h.demo_id;
        h.demo_id = h.demo_id.saturating_sub(1).max(100_000);
        (id, h.visible.len() + 1)
    };
    let test = IncomingBanner {
        toast: rf_win::toasts::Toast {
            id,
            app_id: String::new(),
            app: "JDK-Files".into(),
            title: format!("Notificación de prueba #{count}"),
            body: "Aparece de inmediato sin esperar a la anterior. Mantén Alt + clic izquierdo para arrastrar y anclar en cualquier borde.".into(),
            created: rf_win::toasts::now_unix(),
        },
        links: Default::default(),
        group_ids: vec![id],
    };
    maybe_play_notification_sound(true, cx);
    cx.global_mut::<BannerHost>().queue.push_back(test);
    reflow_and_fill(cx);
}

/// Window IDs owned by the banner host (so `panel.rs` never treats clicks on any banner as external).
pub fn window_ids(cx: &App) -> Vec<WindowId> {
    cx.try_global::<BannerHost>()
        .map(|h| h.pool.iter().map(|s| s.handle.window_id()).collect())
        .unwrap_or_default()
}

/// Clean shutdown when the dock process exits: stops watcher, restores Windows' native banner state, closes windows.
pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        return;
    }
    let host = cx.remove_global::<BannerHost>();
    if let Some(prev) = host.prev_windows_profile {
        let _ = rf_win::toasts::mute::set_profile_name(&prev);
    }
    for slot in host.pool {
        let _ = slot.handle.update(cx, |_, window, _| window.remove_window());
    }
}

fn ensure_mute_guard(cx: &mut App) {
    if !cx.has_global::<BannerHost>() || cx.global::<BannerHost>()._mute_guard.is_some() {
        return;
    }
    let task = cx.spawn(async move |cx| {
        let mut ticks: u32 = 0;
        loop {
            cx.background_executor().timer(MUTE_GUARD_TICK).await;
            ticks = ticks.wrapping_add(1);
            let active = cx
                .update(|cx| cx.try_global::<BannerHost>().is_some_and(|h| h.on && h.mute_windows && h.currently_muted));
            if !active {
                break;
            }
            // Fast (~2 µs) WNF check every 3 s for drift to Unrestricted (0), plus a periodic COM
            // check every ~30 s so PriorityOnly never lingers and lets Rank=1 apps through.
            let drifted_unrestricted = rf_win::toasts::mute::wnf_is_unrestricted() == Some(true);
            if drifted_unrestricted || ticks % 10 == 0 {
                cx.background_executor()
                    .spawn(async {
                        if !rf_win::toasts::mute::is_strictly_muted() {
                            let ok = rf_win::toasts::mute::set_banners_enabled(false);
                            log::info!("notifications (banner): re-applied AlarmsOnly after Windows Focus Assist drift (ok={ok})");
                        }
                    })
                    .await;
            }
        }
    });
    cx.global_mut::<BannerHost>()._mute_guard = Some(task);
}

fn sync_windows_mute(mute_now: bool, cx: &mut App) {
    let was_muted = cx.global::<BannerHost>().currently_muted;
    if mute_now {
        cx.global_mut::<BannerHost>().currently_muted = true;
        ensure_mute_guard(cx);
        if was_muted && rf_win::toasts::mute::wnf_is_unrestricted() == Some(false) {
            return;
        }
        cx.spawn(async move |cx| {
            let prev = cx
                .background_executor()
                .spawn(async {
                    let current = rf_win::toasts::mute::current_profile();
                    if !rf_win::toasts::mute::is_strictly_muted() {
                        let _ = rf_win::toasts::mute::set_banners_enabled(false);
                    }
                    current
                })
                .await;
            let _ = cx.update(|cx| {
                if cx.has_global::<BannerHost>() {
                    let h = cx.global_mut::<BannerHost>();
                    if h.prev_windows_profile.is_none() {
                        h.prev_windows_profile = Some(prev.unwrap_or_else(|| "Microsoft.QuietHoursProfile.Unrestricted".into()));
                    }
                }
            });
        })
        .detach();
    } else {
        cx.global_mut::<BannerHost>().currently_muted = false;
        cx.global_mut::<BannerHost>()._mute_guard = None;
        let restore = cx.global_mut::<BannerHost>().prev_windows_profile.take();
        if was_muted || restore.is_some() {
            let target = restore.unwrap_or_else(|| "Microsoft.QuietHoursProfile.Unrestricted".into());
            cx.background_executor()
                .spawn(async move {
                    let _ = rf_win::toasts::mute::set_profile_name(&target);
                })
                .detach();
        }
    }
}

fn on_event(ev: BannerEvent, cx: &mut App) {
    if !cx.try_global::<BannerHost>().is_some_and(|h| h.on) {
        return;
    }
    match ev {
        BannerEvent::Access(ok) => handle_access_event(ok, cx),
        BannerEvent::Arrived(incoming) => handle_arrived_event(incoming, cx),
        BannerEvent::Vanished(ids) => handle_vanished_event(&ids, cx),
        BannerEvent::GroupIds { app_key, ids } => handle_group_ids_event(&app_key, ids, cx),
    }
}

fn handle_access_event(ok: bool, cx: &mut App) {
    let should_mute = {
        let h = cx.global_mut::<BannerHost>();
        h.access_state = Some(ok);
        h.on && h.mute_windows && ok
    };
    sync_windows_mute(should_mute, cx);
}

fn handle_arrived_event(incoming: IncomingBanner, cx: &mut App) {
    // Re-enforce AlarmsOnly immediately if Windows drifted back to Unrestricted before this toast.
    if is_muting_windows(cx) && rf_win::toasts::mute::wnf_is_unrestricted() == Some(true) {
        sync_windows_mute(true, cx);
    }
    if host::any_fullscreen(cx) || is_user_dnd(cx) {
        return;
    }
    if cx.global::<BannerHost>().currently_muted {
        maybe_play_notification_sound(false, cx);
    }
    {
        let h = cx.global_mut::<BannerHost>();
        // Keep overflow queue bounded so a huge storm never accumulates stale toasts indefinitely.
        if h.queue.len() >= 12 {
            h.queue.pop_front();
        }
        h.queue.push_back(incoming);
    }
    reflow_and_fill(cx);
}

fn handle_vanished_event(ids: &[u32], cx: &mut App) {
    let gone_slots: Vec<usize> = {
        let h = cx.global_mut::<BannerHost>();
        h.queue.retain(|b| !ids.contains(&b.toast.id));
        h.visible
            .iter()
            .filter(|a| ids.contains(&a.item.toast.id) && h.dragging_slot != Some(a.slot))
            .map(|a| a.slot)
            .collect()
    };
    if !gone_slots.is_empty() {
        release_slots(&gone_slots, cx);
        reflow_and_fill(cx);
    }
}

fn handle_group_ids_event(app_key: &str, ids: Vec<u32>, cx: &mut App) {
    let updates: Vec<WindowHandle<BannerView>> = {
        let h = cx.global_mut::<BannerHost>();
        let mut handles = Vec::new();
        for a in &mut h.visible {
            if banner::app_group_key(&a.item.toast) == app_key {
                a.item.group_ids = ids.clone();
                if let Some(p) = h.pool.get(a.slot) {
                    handles.push(p.handle);
                }
            }
        }
        handles
    };
    for handle in updates {
        let ids_c = ids.clone();
        let _ = handle.update(cx, |v, _, cx| v.update_group_ids(ids_c, cx));
    }
}

fn saved_anchor(cx: &App) -> BannerAnchor {
    cx.try_global::<crate::settings::Settings>().map_or_else(BannerAnchor::default, |s| {
        BannerAnchor::new(BannerEdge::from_code(&s.dock_notif_banner_edge), s.dock_notif_banner_pos)
    })
}

fn save_anchor(anchor: BannerAnchor, cx: &mut App) {
    if cx.has_global::<crate::settings::Settings>() {
        let s = cx.global_mut::<crate::settings::Settings>();
        s.dock_notif_banner_edge = anchor.edge.code().to_string();
        s.dock_notif_banner_pos = anchor.pos_milli;
        let snap = s.clone();
        cx.background_executor()
            .spawn(async move {
                snap.save();
            })
            .detach();
    }
}

// ------------------------------------------------------------------ Guaranteed Windows notification sound

/// Plays the user's configured Windows notification sound asynchronously with anti-storm debounce.
/// Reads the real `.wav` from `HKCU\AppEvents\Schemes\Apps\.Default\Notification.Default\.Current`
/// so audio still plays reliably even while Windows Focus Assist (`PriorityOnly`) silences native toasts.
fn maybe_play_notification_sound(force: bool, cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        return;
    }
    let now = Instant::now();
    {
        let h = cx.global_mut::<BannerHost>();
        if !force && h.last_sound_at.is_some_and(|t| now.duration_since(t) < SOUND_DEBOUNCE) {
            return;
        }
        h.last_sound_at = Some(now);
    }
    cx.background_executor()
        .spawn(async {
            play_windows_notification_chime();
        })
        .detach();
}

fn play_windows_notification_chime() {
    if std::env::var_os("RUSTYFILES_MUTE").is_some() {
        return;
    }
    #[cfg(windows)]
    {
        use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
        use windows::core::PCWSTR;
        if let Some(wav_path) = read_notification_wav_path() {
            if wav_path.is_empty() {
                // User explicitly mapped Notification.Default to "(None)" in Windows Sound settings.
                return;
            }
            let wide: Vec<u16> = wav_path.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is a valid null-terminated UTF-16 path alive across `PlaySoundW` (`SND_FILENAME | SND_ASYNC`).
            if unsafe { PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT).as_bool() } {
                return;
            }
        }
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let fallback = format!(r"{sys_root}\Media\Windows Notify System Generic.wav");
        if std::path::Path::new(&fallback).is_file() {
            let wide: Vec<u16> = fallback.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is a valid null-terminated UTF-16 path to an existing Windows system WAV file.
            if unsafe { PlaySoundW(PCWSTR(wide.as_ptr()), None, SND_FILENAME | SND_ASYNC | SND_NODEFAULT).as_bool() } {
                return;
            }
        }
    }
    rf_win::sound::notify();
}

#[cfg(windows)]
fn read_notification_wav_path() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    let subkey = w!(r"AppEvents\Schemes\Apps\.Default\Notification.Default\.Current");
    let mut bytes = 0u32;
    // SAFETY: Queries required buffer size for default string value under HKCU.
    let rc = unsafe { RegGetValueW(HKEY_CURRENT_USER, subkey, None, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, None, Some(&mut bytes)) };
    if rc.is_err() || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize / 2) + 1];
    // SAFETY: `buf` has at least `bytes` capacity for the registry string value.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            None,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if rc.is_err() {
        return None;
    }
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    let raw = String::from_utf16_lossy(&buf[..end]).trim().to_string();
    if raw.is_empty() {
        return Some(String::new());
    }
    let expanded = rf_win::localized::expand_env(&raw);
    if std::path::Path::new(&expanded).is_absolute() {
        Some(expanded)
    } else {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        Some(format!(r"{sys_root}\Media\{expanded}"))
    }
}

// ------------------------------------------------------------------ Variable content sizing

fn estimate_wrapped_lines(text: &str, inner_w: f32, font_px: f32) -> usize {
    let text = text.trim();
    if text.is_empty() {
        return 0;
    }
    let avail = inner_w.max(120.0);
    let mut total = 0usize;
    for line in text.lines() {
        let px_w: f32 = line
            .chars()
            .map(|c| {
                let factor = match c {
                    'i' | 'l' | 'I' | '!' | '|' | '.' | ',' | ':' | ';' | '\'' | ' ' => 0.34,
                    'm' | 'w' | 'M' | 'W' => 0.86,
                    'A'..='Z' => 0.72,
                    c if c.is_ascii() => 0.56,
                    _ => 1.18, // Emoji / wide symbols
                };
                font_px * factor
            })
            .sum();
        let lines = ((px_w * 1.16) / avail).ceil().max(1.0) as usize;
        total += lines;
    }
    total.max(1)
}

/// Computes dynamic `(width, height)` in logical px so the entire title, emojis, full body, and
/// actions fit cleanly without clipping, bounded gracefully within the active monitor work area.
fn measure_banner_size(item: &IncomingBanner, max_work_h: f32) -> (f32, f32) {
    let title = item.toast.title.trim();
    let body = rf_win::toasts::body_lines(&item.toast.body);
    let longest_chars = title.chars().count().max(body.chars().count());
    let width = if longest_chars > 95 {
        BANNER_MAX_W
    } else if longest_chars > 46 {
        let t = ((longest_chars - 46) as f32 / 49.0).clamp(0.0, 1.0);
        (BANNER_MIN_W + (BANNER_MAX_W - BANNER_MIN_W) * t).round()
    } else {
        BANNER_MIN_W
    };
    let inner_w = width - 32.0;
    let title_lines = estimate_wrapped_lines(title, inner_w, 14.0);
    let body_lines = estimate_wrapped_lines(&body, inner_w, 12.5);

    let mut h = 24.0 + 4.0 + HEADER_H + HINT_H + 18.0;
    if title_lines > 0 {
        h += (title_lines as f32) * TITLE_LINE_H + 8.0;
    }
    if body_lines > 0 {
        h += (body_lines as f32) * BODY_LINE_H + 8.0;
    }
    if !item.links.actions.is_empty() {
        h += ACTIONS_H + 6.0;
    }
    let max_h = (max_work_h - 48.0).clamp(260.0, 480.0);
    (width, h.ceil().clamp(108.0, max_h))
}

// ------------------------------------------------------------------ Multi-banner pool & perimeter reflow

fn close_slot<const N: usize>(cx: &mut App) {
    release_slots(&[N], cx);
    reflow_and_fill(cx);
}

fn on_slot_close(slot: usize) -> fn(&mut App) {
    match slot {
        0 => close_slot::<0>,
        1 => close_slot::<1>,
        2 => close_slot::<2>,
        3 => close_slot::<3>,
        4 => close_slot::<4>,
        _ => hide_all_windows,
    }
}

/// Acquires a free pooled popup window (creating one lazily up to `MAX_VISIBLE_BANNERS`).
fn acquire_pool_slot(near: Rect, size_logical: (f32, f32), scale: f32, cx: &mut App) -> Option<(usize, WindowHandle<BannerView>, isize)> {
    if let Some(idx) = cx.global::<BannerHost>().pool.iter().position(|s| !s.in_use) {
        let h = cx.global_mut::<BannerHost>();
        h.pool[idx].in_use = true;
        return Some((idx, h.pool[idx].handle, h.pool[idx].hwnd));
    }
    if cx.global::<BannerHost>().pool.len() >= MAX_VISIBLE_BANNERS {
        return None;
    }
    let display = cx.primary_display().map(|d| d.id());
    let slot_idx = cx.global::<BannerHost>().pool.len();
    let handle = popup_win::open_hidden(
        size_logical,
        display,
        near,
        scale,
        on_slot_close(slot_idx),
        move |_, _| BannerView::new(slot_idx),
        cx,
    )?;
    let hwnd = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok().filter(|h| *h != 0)?;
    if let Err(e) = rf_win::dock::island::make_popup(hwnd) {
        log::warn!("notifications (banner): make_popup failed for slot {slot_idx}: {e:#}");
    }
    let h = cx.global_mut::<BannerHost>();
    h.pool.push(PoolSlot { handle, hwnd, in_use: true });
    Some((slot_idx, handle, hwnd))
}

/// Immediately lays out all visible banners and promotes queued arrivals into perimeter slots
/// without waiting for earlier notifications to expire.
fn reflow_and_fill(cx: &mut App) {
    if !cx.has_global::<BannerHost>() || cx.global::<BannerHost>().dragging_slot.is_some() {
        return;
    }
    let Some((scale, work)) = host::monitor_work(cx) else { return };
    let max_work_h = (work.height() as f32 / scale.max(1.0)).max(360.0);
    let anchor = saved_anchor(cx);
    let dark = cx.try_global::<look::Env>().is_none_or(|e| e.dark);
    let arke = crate::settings::theme_override() == crate::settings::ThemePref::ArkeGlass;

    // Collect sizes of active banners + up to the remaining capacity from queue.
    let (existing_count, planned_sizes): (usize, Vec<(f32, f32)>) = {
        let h = cx.global_mut::<BannerHost>();
        h.scale = scale;
        h.work = work;
        let existing = h.visible.len();
        let mut sizes: Vec<(f32, f32)> = h.visible.iter().map(|a| a.size_logical).collect();
        let room = MAX_VISIBLE_BANNERS.saturating_sub(existing);
        for item in h.queue.iter().take(room) {
            sizes.push(measure_banner_size(item, max_work_h));
        }
        (existing, sizes)
    };

    if planned_sizes.is_empty() {
        return;
    }
    let rects = banner_snap::place_banner_stack(anchor, &planned_sizes, scale, work);

    // 1. Atomically reposition existing visible banners if their perimeter slot shifted.
    let mut moves: Vec<(isize, Rect)> = Vec::new();
    {
        let h = cx.global_mut::<BannerHost>();
        for (idx, active) in h.visible.iter_mut().enumerate() {
            if let Some(&new_rect) = rects.get(idx)
                && active.rect != new_rect
            {
                active.rect = new_rect;
                if let Some(p) = h.pool.get(active.slot) {
                    moves.push((p.hwnd, new_rect));
                }
            }
        }
    }
    if !moves.is_empty() {
        rf_win::dock::island::place_batch(&moves);
    }

    // 2. Promote every newly fitting queued banner into screen immediately.
    let to_promote = rects.len().saturating_sub(existing_count);
    for k in 0..to_promote {
        let rect = rects[existing_count + k];
        let size_logical = planned_sizes[existing_count + k];
        let Some(item) = cx.global_mut::<BannerHost>().queue.pop_front() else { break };
        let Some((slot, handle, hwnd)) = acquire_pool_slot(rect, size_logical, scale, cx) else {
            cx.global_mut::<BannerHost>().queue.push_front(item);
            break;
        };
        let seq = {
            let h = cx.global_mut::<BannerHost>();
            h.next_seq = h.next_seq.wrapping_add(1);
            let seq = h.next_seq;
            h.visible.push(ActiveBanner {
                slot,
                item: item.clone(),
                size_logical,
                rect,
                seq,
                hovered: false,
            });
            seq
        };
        show_slot(slot, seq, handle, hwnd, item, rect, dark, arke, anchor.edge, cx);
    }
}

#[allow(clippy::too_many_arguments)]
fn show_slot(
    slot: usize,
    seq: u64,
    handle: WindowHandle<BannerView>,
    hwnd: isize,
    item: IncomingBanner,
    rect: Rect,
    dark: bool,
    arke: bool,
    edge: BannerEdge,
    cx: &mut App,
) {
    let _ = handle.update(cx, |v, window, cx| {
        v.set(slot, item, dark, arke, edge, cx);
        window.refresh();
    });

    cx.spawn(async move |cx| {
        cx.background_executor().timer(PAINT_WAIT).await;
        if !cx.update(|cx| is_slot_seq(slot, seq, cx)) {
            return;
        }
        if !geo::show_at(hwnd, rect) {
            log::warn!("notifications (banner): show_at failed for slot {slot} hwnd {hwnd:#x}");
        }
        if rf_win::dock::island::rect(hwnd) != Some(rect) {
            geo::show_at(hwnd, rect);
        }
        let _ = handle.update(cx, |_, window, cx| {
            window.refresh();
            cx.notify();
        });
        cx.background_executor().timer(Duration::from_millis(32)).await;
        if cx.update(|cx| is_slot_seq(slot, seq, cx)) {
            let _ = handle.update(cx, |_, window, _| window.refresh());
        }
        schedule_auto_hide_slot(slot, seq, AUTO_HIDE, cx);
    })
    .detach();
}

fn schedule_auto_hide_slot(slot: usize, seq: u64, wait: Duration, cx: &mut AsyncApp) {
    cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            let should_hide = cx.try_global::<BannerHost>().is_some_and(|h| {
                h.dragging_slot != Some(slot)
                    && h.visible.iter().any(|a| a.slot == slot && a.seq == seq && !a.hovered)
            });
            if should_hide {
                release_slots(&[slot], cx);
                reflow_and_fill(cx);
            }
        });
    })
    .detach();
}

fn is_slot_seq(slot: usize, seq: u64, cx: &App) -> bool {
    cx.try_global::<BannerHost>()
        .is_some_and(|h| h.visible.iter().any(|a| a.slot == slot && a.seq == seq))
}

fn release_slots(slots: &[usize], cx: &mut App) {
    if !cx.has_global::<BannerHost>() || slots.is_empty() {
        return;
    }
    let to_hide: Vec<(usize, WindowHandle<BannerView>, isize)> = {
        let h = cx.global_mut::<BannerHost>();
        h.visible.retain(|a| !slots.contains(&a.slot));
        let mut out = Vec::new();
        for &slot in slots {
            if h.dragging_slot == Some(slot) {
                h.dragging_slot = None;
            }
            if let Some(p) = h.pool.get_mut(slot) {
                p.in_use = false;
                out.push((slot, p.handle, p.hwnd));
            }
        }
        out
    };
    // Hide the native HWND synchronously so an immediate slot reuse never flashes stale content
    // at the old position; defer clearing the GPUI view and guard against synchronous reuse.
    for &(_, _, hwnd) in &to_hide {
        geo::hide(hwnd);
    }
    cx.spawn(async move |cx| {
        cx.update(|cx| {
            for (slot, handle, _) in to_hide {
                let still_free = cx
                    .try_global::<BannerHost>()
                    .is_some_and(|h| h.pool.get(slot).is_some_and(|p| !p.in_use));
                if still_free {
                    let _ = handle.update(cx, |v, _, cx| v.clear(cx));
                }
            }
        });
    })
    .detach();
}

fn hide_all_windows(cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        return;
    }
    let slots: Vec<usize> = cx.global::<BannerHost>().visible.iter().map(|a| a.slot).collect();
    cx.global_mut::<BannerHost>().queue.clear();
    release_slots(&slots, cx);
}

fn dismiss_one(slot: usize, id: u32, cx: &mut App) {
    if let Some(w) = cx.try_global::<BannerHost>().and_then(|h| h.watch.as_ref()) {
        w.remove(id);
    }
    release_slots(&[slot], cx);
    reflow_and_fill(cx);
}

fn dismiss_group(ids: Vec<u32>, cx: &mut App) {
    let slots: Vec<usize> = if cx.has_global::<BannerHost>() {
        let h = cx.global_mut::<BannerHost>();
        if let Some(w) = h.watch.as_ref() {
            w.remove_many(ids.clone());
        }
        h.queue.retain(|b| !ids.contains(&b.toast.id));
        h.visible.iter().filter(|a| ids.contains(&a.item.toast.id)).map(|a| a.slot).collect()
    } else {
        Vec::new()
    };
    release_slots(&slots, cx);
    reflow_and_fill(cx);
}

fn open_protocol_uri(uri: String) {
    rf_win::look::win::allow_any_foreground();
    std::thread::spawn(move || {
        let ok = rf_win::sta::call(Duration::from_secs(15), move || rf_win::shell::open(std::path::Path::new(&uri))).and_then(Result::ok);
        if ok.is_none() {
            log::warn!("notifications (banner): protocol action could not be opened");
        }
    });
}

fn open_banner_target(slot: usize, app_id: String, app_name: String, launch_uri: Option<String>, cx: &mut App) {
    if let Some(uri) = launch_uri {
        open_protocol_uri(uri);
        release_slots(&[slot], cx);
        reflow_and_fill(cx);
        return;
    }
    if !app_id.trim().is_empty() {
        let app = AppEntry { name: app_name, id: app_id };
        cx.background_executor()
            .spawn(async move {
                let groups = rf_win::dock::identity::running_groups();
                if let Some(hwnd) = groups.iter().find(|(id, _)| id.eq_ignore_ascii_case(&app.id)).and_then(|(_, ws)| ws.first()).map(|w| w.hwnd) {
                    rf_win::dock::launch::activate(hwnd);
                } else {
                    let _ = startapps::launch(&app);
                }
            })
            .detach();
    }
    release_slots(&[slot], cx);
    reflow_and_fill(cx);
}

fn set_slot_hovered(slot: usize, hovered: bool, cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        return;
    }
    let reschedule = {
        let h = cx.global_mut::<BannerHost>();
        let Some(active) = h.visible.iter_mut().find(|a| a.slot == slot) else { return };
        if active.hovered == hovered {
            return;
        }
        active.hovered = hovered;
        if !hovered && h.dragging_slot != Some(slot) {
            h.next_seq = h.next_seq.wrapping_add(1);
            active.seq = h.next_seq;
            Some(active.seq)
        } else {
            None
        }
    };
    if let Some(seq) = reschedule {
        cx.spawn(async move |cx| {
            schedule_auto_hide_slot(slot, seq, Duration::from_millis(2_500), cx);
        })
        .detach();
    }
}

/// Begins `Alt + Left-click` free dragging on `slot`, snapping magnetically on release and
/// reflowing all remaining simultaneous banners around the new anchor edge.
fn begin_alt_drag(slot: usize, cx: &mut App) {
    if !cx.has_global::<BannerHost>() {
        return;
    }
    let (handle, hwnd, fallback_work, fallback_scale) = {
        let h = cx.global_mut::<BannerHost>();
        if h.dragging_slot.is_some() || !h.visible.iter().any(|a| a.slot == slot) {
            return;
        }
        let Some(p) = h.pool.get(slot) else { return };
        h.dragging_slot = Some(slot);
        (p.handle, p.hwnd, h.work, h.scale)
    };

    let Some(start_cursor) = geo::cursor() else {
        if cx.has_global::<BannerHost>() {
            cx.global_mut::<BannerHost>().dragging_slot = None;
        }
        return;
    };
    let Some(start_rect) = rf_win::dock::island::rect(hwnd) else {
        if cx.has_global::<BannerHost>() {
            cx.global_mut::<BannerHost>().dragging_slot = None;
        }
        return;
    };

    let off_x = start_cursor.0 - start_rect.left;
    let off_y = start_cursor.1 - start_rect.top;
    let win_w = start_rect.width();
    let win_h = start_rect.height();

    let _ = handle.update(cx, |v, _, cx| v.set_dragging(true, None, cx));

    cx.spawn(async move |cx| {
        let mut last_rect = start_rect;
        let mut last_work = fallback_work;
        let mut last_scale = fallback_scale;
        let mut last_edge: Option<BannerEdge> = None;

        while banner::is_left_mouse_down() {
            if let Some((cx_pt, cy_pt)) = geo::cursor() {
                if let Some(mon) = monitor_lookup::monitor_at(cx_pt, cy_pt) {
                    last_work = mon.work;
                    last_scale = mon.scale();
                }
                let next = banner_snap::clamp_drag(cx_pt - off_x, cy_pt - off_y, win_w, win_h, last_work);
                if next != last_rect {
                    last_rect = next;
                    rf_win::dock::island::place(hwnd, next);
                    let (cand, _) = banner_snap::snap_to_edge(next, last_work, last_scale);
                    if last_edge != Some(cand.edge) {
                        last_edge = Some(cand.edge);
                        let _ = handle.update(cx, |v, _, cx| v.set_dragging(true, Some(cand.edge), cx));
                    }
                }
            }
            cx.background_executor().timer(DRAG_TICK).await;
        }

        let (anchor, snapped) = banner_snap::snap_to_edge(last_rect, last_work, last_scale);
        rf_win::dock::island::place(hwnd, snapped);
        let seq = cx.update(|cx| {
            save_anchor(anchor, cx);
            let _ = handle.update(cx, |v, _, cx| v.set_dragging(false, Some(anchor.edge), cx));
            if !cx.has_global::<BannerHost>() {
                return 0;
            }
            let seq = {
                let h = cx.global_mut::<BannerHost>();
                h.dragging_slot = None;
                h.work = last_work;
                h.scale = last_scale;
                // Move the dragged banner to index 0 so it defines the anchor and others arrange around it.
                if let Some(pos) = h.visible.iter().position(|a| a.slot == slot) {
                    let mut dragged = h.visible.remove(pos);
                    h.next_seq = h.next_seq.wrapping_add(1);
                    dragged.seq = h.next_seq;
                    dragged.rect = snapped;
                    let s = dragged.seq;
                    h.visible.insert(0, dragged);
                    s
                } else {
                    0
                }
            };
            reflow_and_fill(cx);
            seq
        });
        if seq != 0 {
            schedule_auto_hide_slot(slot, seq, POST_SNAP_HOLD, cx);
        }
    })
    .detach();
}

// ------------------------------------------------------------------ Floating banner view

fn edge_label(edge: BannerEdge) -> &'static str {
    match edge {
        BannerEdge::Left => t!("Sol kenar"),
        BannerEdge::Right => t!("Sağ kenar"),
        BannerEdge::Top => t!("Üst kenar"),
        BannerEdge::Bottom => t!("Alt kenar"),
    }
}

pub struct BannerView {
    slot: usize,
    item: Option<IncomingBanner>,
    dark: bool,
    arke: bool,
    dragging: bool,
    snap_edge: BannerEdge,
}

impl BannerView {
    fn new(slot: usize) -> Self {
        Self {
            slot,
            item: None,
            dark: true,
            arke: false,
            dragging: false,
            snap_edge: BannerEdge::default(),
        }
    }

    fn set(&mut self, slot: usize, item: IncomingBanner, dark: bool, arke: bool, edge: BannerEdge, cx: &mut Context<Self>) {
        self.slot = slot;
        self.item = Some(item);
        self.dark = dark;
        self.arke = arke;
        self.dragging = false;
        self.snap_edge = edge;
        cx.notify();
    }

    fn update_group_ids(&mut self, ids: Vec<u32>, cx: &mut Context<Self>) {
        if let Some(item) = self.item.as_mut() {
            item.group_ids = ids;
            cx.notify();
        }
    }

    fn set_dragging(&mut self, dragging: bool, edge: Option<BannerEdge>, cx: &mut Context<Self>) {
        self.dragging = dragging;
        if let Some(e) = edge {
            self.snap_edge = e;
        }
        cx.notify();
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.item = None;
        self.dragging = false;
        cx.notify();
    }
}

impl Render for BannerView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let Some(item) = self.item.clone() else {
            return div().size_full().into_any_element();
        };
        let slot = self.slot;
        let bg = if self.arke {
            Tint::new(0x0E131D, 0.94).hsla()
        } else if self.dark {
            Tint::new(0x161922, 0.96).hsla()
        } else {
            Tint::new(0xF8FAFC, 0.97).hsla()
        };
        let dark_surface = bg.l < 0.50;
        let raw_accent: Hsla = rgb(rf_win::accent::color()).into();
        let accent = if dark_surface {
            hsla(raw_accent.h, raw_accent.s.max(0.68), raw_accent.l.max(0.68), 1.0)
        } else {
            hsla(raw_accent.h, raw_accent.s.max(0.68), raw_accent.l.min(0.42), 1.0)
        };
        let border = if self.dragging {
            accent
        } else if dark_surface {
            Tint::new(0xFFFFFF, 0.24).hsla()
        } else {
            Tint::new(0x0F172A, 0.20).hsla()
        };
        let text_main = if dark_surface { Tint::new(0xF8FAFC, 0.99).hsla() } else { Tint::new(0x0F172A, 0.99).hsla() };
        let text_sec = if dark_surface { Tint::new(0xE2E8F0, 0.92).hsla() } else { Tint::new(0x1E293B, 0.90).hsla() };
        let text_muted = if dark_surface { Tint::new(0xB8C7DC, 0.80).hsla() } else { Tint::new(0x475569, 0.82).hsla() };
        let btn_hover = if dark_surface { Tint::new(0xFFFFFF, 0.20).hsla() } else { Tint::new(0x0F172A, 0.14).hsla() };
        let chip_bg = if dark_surface { Tint::new(0xFFFFFF, 0.13).hsla() } else { Tint::new(0x0F172A, 0.08).hsla() };
        let chip_border = if dark_surface { Tint::new(0xFFFFFF, 0.22).hsla() } else { Tint::new(0x0F172A, 0.18).hsla() };

        let id = item.toast.id;
        let app_id = item.toast.app_id.clone();
        let app_name = if item.toast.app.trim().is_empty() { t!("Bildirim").to_string() } else { item.toast.app.clone() };
        let title = item.toast.title.clone();
        let body = rf_win::toasts::body_lines(&item.toast.body);
        let group_ids = item.group_ids.clone();
        let group_count = group_ids.len();
        let launch_uri = item.links.launch_uri.clone();
        let actions: Vec<ToastAction> = item.links.actions.clone();
        let dragging = self.dragging;
        let snap_label = edge_label(self.snap_edge);

        let app_for_click = app_id.clone();
        let name_for_click = app_name.clone();
        let uri_for_click = launch_uri.clone();

        v_flex()
            .id(("notif-banner-root", slot))
            .size_full()
            .p(px(12.))
            .gap(px(6.))
            .rounded(px(14.))
            .bg(bg)
            .border(px(if dragging { 2.0 } else { 1.0 }))
            .border_color(border)
            .text_color(text_main)
            .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::PointingHand })
            .on_hover(move |hovered, _, cx| set_slot_hovered(slot, *hovered, cx))
            .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                if ev.modifiers.alt || banner::is_alt_down() {
                    cx.stop_propagation();
                    begin_alt_drag(slot, cx);
                }
            })
            .on_click(move |_, _, cx| {
                if !banner::is_alt_down() && !cx.try_global::<BannerHost>().is_some_and(|h| h.dragging_slot.is_some()) {
                    open_banner_target(slot, app_for_click.clone(), name_for_click.clone(), uri_for_click.clone(), cx);
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.))
                    .child(Icon::new(L::Bell).size(px(13.)).text_color(accent))
                    .child(div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(text_sec).child(app_name))
                    .when(group_count > 1, move |d| {
                        let gids = group_ids.clone();
                        d.child(
                            div()
                                .id(("banner-clear-group", slot))
                                .h(px(22.))
                                .px(px(7.))
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .rounded(px(6.))
                                .bg(chip_bg)
                                .border_1()
                                .border_color(chip_border)
                                .text_size(px(11.))
                                .text_color(text_main)
                                .cursor_pointer()
                                .hover(move |s| s.bg(btn_hover))
                                .child(format!("{} ({})", t!("Grubu temizle"), group_count))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    dismiss_group(gids.clone(), cx);
                                }),
                        )
                    })
                    .child(
                        div()
                            .id(("banner-close-one", slot))
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(move |s| s.bg(btn_hover))
                            .child(Icon::new(L::X).size(px(13.)).text_color(text_main))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                dismiss_one(slot, id, cx);
                            }),
                    ),
            )
            .when(!title.is_empty(), |d| {
                d.child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .text_sm()
                        .line_height(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
            })
            .when(!body.is_empty(), |d| {
                d.child(
                    div()
                        .id(("banner-body-scroll", slot))
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(text_sec)
                        .child(body),
                )
            })
            .when(!actions.is_empty(), |d| {
                d.child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .flex_wrap()
                        .pt(px(2.))
                        .gap(px(6.))
                        .children(actions.into_iter().enumerate().map(move |(idx, act)| {
                            let uri = act.protocol_uri.clone();
                            div()
                                .id(("banner-action", slot * 16 + idx))
                                .h(px(24.))
                                .px(px(9.))
                                .flex()
                                .items_center()
                                .rounded(px(7.))
                                .bg(chip_bg)
                                .border_1()
                                .border_color(chip_border)
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(text_main)
                                .cursor_pointer()
                                .hover(move |s| s.bg(btn_hover))
                                .child(act.label)
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    open_protocol_uri(uri.clone());
                                    release_slots(&[slot], cx);
                                    reflow_and_fill(cx);
                                })
                        })),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .flex_shrink_0()
                    .pt(px(1.))
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(if dragging { accent } else { text_muted })
                            .child(if dragging {
                                format!("{}: {snap_label}", t!("Mıknatıslanacak kenar"))
                            } else {
                                t!("Taşımak için Alt + sol tıkla sürükleyin").to_string()
                            }),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn banner_with(title: &str, body: &str) -> IncomingBanner {
        IncomingBanner {
            toast: rf_win::toasts::Toast {
                id: 1,
                app_id: String::new(),
                app: "Opera".into(),
                title: title.into(),
                body: body.into(),
                created: 0,
            },
            links: Default::default(),
            group_ids: vec![1],
        }
    }

    #[test]
    fn variable_banner_size_expands_for_long_titles_emojis_and_multiline_bodies() {
        let short = measure_banner_size(&banner_with("Hola", "Mensaje breve"), 1040.0);
        let long_caps = measure_banner_size(
            &banner_with(
                "LOS FUMETAS - PAJEROS QLOS 🔥🦅😂 (GRUPO DE AMIGOS 2026)",
                "Rodrigo Oliva: Reaccionó con ❤️ a \"wn juntemonos pos oliva para jugar una partida larga hoy en la noche\"",
            ),
            1040.0,
        );
        assert!(long_caps.0 > short.0, "long message should widen banner: {long_caps:?} vs {short:?}");
        assert!(long_caps.1 > short.1 + 30.0, "multi-line wrapped title + body must grow vertically: {long_caps:?} vs {short:?}");
        assert!(long_caps.1 <= 480.0);
    }
}
