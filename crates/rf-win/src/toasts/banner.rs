//! Low-latency live watcher for Rustyfiles' floating magnetic notification banners.
//!
//! Unlike `hint.rs` (which uses a 300 ms watcher debounce + 800 ms settle + 3 s minimum gap for
//! the quiet bell badge), this watcher uses a 35 ms `ReadDirectoryChangesW` debounce and a 45 ms
//! settle window while keeping the `db_stamp` self-write echo guard from issue 824. New toasts are
//! delivered to the banner UI within ~50-90 ms of Windows writing them, enriched with safe protocol
//! actions from [`super::xml_actions`], and never firing stale pre-existing notifications on startup.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use windows::UI::Notifications::Management::UserNotificationListener;
use windows::UI::Notifications::NotificationKinds;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MENU};

use super::hint::{db_stamp, notifications_dir};
use super::xml_actions::{self, ToastLinks};
use super::{Fake, Toast, fake_from_env, fake_toasts, group, now_unix};
use crate::sysstatus::{Subscription, init_mta};
use crate::watch::DirWatch;

/// Fast folder-watch debounce for live banners (down from 300 ms in `hint.rs`).
const WATCH_DEBOUNCE: Duration = Duration::from_millis(35);
/// Short settle wait after the last WAL write before calling `GetNotificationsAsync`.
const FAST_SETTLE: Duration = Duration::from_millis(45);
/// Minimum gap between consecutive WinRT reads so bursts don't spin `wpndatabase.db`.
const FAST_MIN_GAP: Duration = Duration::from_millis(250);
/// Lightweight fallback poll interval when directory watcher is active so WAL writes without NTFS
/// metadata bumps are still caught quickly without burning WinRT RPC overhead.
const FALLBACK_POLL_WATCH: Duration = Duration::from_millis(2500);
/// Fallback poll interval when folder watch is unavailable.
const FALLBACK_POLL_NO_WATCH: Duration = Duration::from_millis(1200);
/// How long to ignore folder echoes when our own WinRT read modified `wpndatabase.db*` (issue 824).
const ECHO_GUARD: Duration = Duration::from_millis(900);

/// A freshly arrived notification delivered to the floating banner UI.
#[derive(Clone, Debug)]
pub struct IncomingBanner {
    pub toast: Toast,
    pub links: ToastLinks,
    /// All active notification IDs currently belonging to the same app group (for one-click group clear).
    pub group_ids: Vec<u32>,
}

/// Events sent from the low-latency watcher thread to the UI.
#[derive(Clone, Debug)]
pub enum BannerEvent {
    /// Reports whether WinRT `UserNotificationListener` access is currently granted (`true`) or unavailable/denied (`false`).
    Access(bool),
    Arrived(IncomingBanner),
    /// Active IDs that disappeared from Windows' list (dismissed elsewhere or expired).
    Vanished(Vec<u32>),
    /// Updated group ID list for a currently shown app group.
    GroupIds { app_key: String, ids: Vec<u32> },
}

enum Msg {
    Hint(Instant),
    Remove(u32),
    RemoveMany(Vec<u32>),
    Pause(bool),
    Quit,
}

/// Handle to the live low-latency banner watcher. Dropping it stops the thread and folder watch.
pub struct BannerWatch {
    tx: Sender<Msg>,
    _watch: Option<DirWatch>,
    _end: Subscription,
}

impl BannerWatch {
    pub fn remove(&self, id: u32) {
        let _ = self.tx.send(Msg::Remove(id));
    }

    pub fn remove_many(&self, ids: Vec<u32>) {
        if !ids.is_empty() {
            let _ = self.tx.send(Msg::RemoveMany(ids));
        }
    }

    pub fn pause(&self, paused: bool) {
        let _ = self.tx.send(Msg::Pause(paused));
    }
}

/// Whether either `Alt` key (`VK_MENU`) is currently held down.
pub fn is_alt_down() -> bool {
    // SAFETY: `GetAsyncKeyState` is a pure read of keyboard state with no pointer arguments.
    unsafe { (GetAsyncKeyState(i32::from(VK_MENU.0)) as u16 & 0x8000) != 0 }
}

/// Whether the primary (left) mouse button is currently pressed.
pub fn is_left_mouse_down() -> bool {
    // SAFETY: `GetAsyncKeyState` is a pure read of mouse button state with no pointer arguments.
    unsafe { (GetAsyncKeyState(i32::from(VK_LBUTTON.0)) as u16 & 0x8000) != 0 }
}

/// Stable lower-case grouping key matching `toasts::group`.
pub fn app_group_key(t: &Toast) -> String {
    if t.app_id.trim().is_empty() { t.app.trim().to_lowercase() } else { t.app_id.trim().to_lowercase() }
}

/// Starts the low-latency watcher. Pre-existing notifications are recorded as already seen so they
/// do not flood the screen on startup; every newly arriving notification triggers `callback`.
pub fn start(callback: impl Fn(BannerEvent) + Send + 'static) -> BannerWatch {
    let (tx, rx) = channel::<Msg>();
    let fake = fake_from_env();
    let dir = fake.is_none().then(|| notifications_dir().filter(|d| d.is_dir())).flatten();
    let hint_tx = tx.clone();
    let watch = dir.as_ref().and_then(|d| {
        crate::watch::watch_dir(d, WATCH_DEBOUNCE, move || {
            let _ = hint_tx.send(Msg::Hint(Instant::now()));
        })
        .map_err(|e| log::debug!("notifications (banner): folder watch unavailable ({e})"))
        .ok()
    });

    let watch_active = watch.is_some();
    let fallback_poll = if watch_active { FALLBACK_POLL_WATCH } else { FALLBACK_POLL_NO_WATCH };

    let spawned = std::thread::Builder::new().name("rf-toast-banner".into()).spawn(move || {
        init_mta();
        let listener = if fake.is_some() { None } else { UserNotificationListener::Current().ok() };
        let mut fake_queue: Vec<Toast> = match fake {
            Some(Fake::Arriving) => fake_toasts(now_unix()),
            _ => Vec::new(),
        };
        let mut fake_live: Vec<Toast> = Vec::new();

        let mut seen: HashSet<u32> = HashSet::new();
        let mut active_ids: HashSet<u32> = HashSet::new();
        let mut cached_toasts: HashMap<u32, Toast> = HashMap::new();
        let mut initialized = false;
        let mut paused = false;
        let mut pending_hint: Option<Instant> = None;
        let mut ignore_until: Option<Instant> = None;

        let read_toasts = |listener: Option<&UserNotificationListener>,
                           fake: Option<Fake>,
                           initialized: bool,
                           fake_queue: &mut Vec<Toast>,
                           fake_live: &mut Vec<Toast>,
                           cache: &mut HashMap<u32, Toast>|
         -> Result<Vec<u32>, &'static str> {
            if fake.is_some() {
                if !fake_queue.is_empty() && initialized {
                    fake_live.push(fake_queue.remove(0));
                }
                let mut ids = Vec::with_capacity(fake_live.len());
                for t in fake_live.iter() {
                    cache.entry(t.id).or_insert_with(|| t.clone());
                    ids.push(t.id);
                }
                return Ok(ids);
            }
            let Some(l) = listener else {
                return Err("UserNotificationListener::Current() unavailable");
            };
            let Ok(status) = l.GetAccessStatus() else {
                return Err("GetAccessStatus() failed");
            };
            if status != windows::UI::Notifications::Management::UserNotificationListenerAccessStatus::Allowed {
                return Err("notification access not granted");
            }
            let Ok(op) = l.GetNotificationsAsync(NotificationKinds::Toast) else {
                return Err("GetNotificationsAsync failed");
            };
            let Ok(list) = op.join() else {
                return Err("GetNotificationsAsync join failed");
            };
            let n = list.Size().unwrap_or(0);
            let mut ids = Vec::with_capacity(n as usize);
            for i in 0..n {
                let Ok(item) = list.GetAt(i) else { continue };
                let Ok(id) = item.Id() else { continue };
                ids.push(id);
                // Only pay the ~10 WinRT COM RPC calls in `read_toast_pub` for brand-new IDs!
                if !cache.contains_key(&id)
                    && let Some(t) = super::listener::read_toast_pub(&item)
                {
                    cache.insert(id, t);
                }
            }
            Ok(ids)
        };

        // Initial seed: remember existing IDs without showing banners for old notifications.
        let (mut last_read, mut last_access) = match read_toasts(listener.as_ref(), fake, initialized, &mut fake_queue, &mut fake_live, &mut cached_toasts) {
            Ok(initial) => {
                for id in initial {
                    seen.insert(id);
                    active_ids.insert(id);
                }
                initialized = true;
                callback(BannerEvent::Access(true));
                (Some(Instant::now()), Some(true))
            }
            Err(reason) => {
                log::warn!("notifications (banner): initial read unavailable ({reason}); keeping native Windows banners active");
                callback(BannerEvent::Access(false));
                (Some(Instant::now()), Some(false))
            }
        };

        loop {
            let deadline = if fake == Some(Fake::Arriving) && !fake_queue.is_empty() {
                Some(Instant::now() + Duration::from_secs(2))
            } else if paused {
                None
            } else if let Some(h) = pending_hint {
                let earliest = last_read.map_or(h, |lr| lr + FAST_MIN_GAP);
                Some((h + FAST_SETTLE).max(earliest))
            } else {
                // Lightweight fallback poll so WAL writes without NTFS metadata bumps never get dropped.
                let base = last_read.unwrap_or_else(Instant::now);
                Some(base + fallback_poll)
            };

            let msg = match deadline {
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };

            match msg {
                Some(Msg::Quit) => break,
                Some(Msg::Pause(p)) => {
                    paused = p;
                    if paused {
                        pending_hint = None;
                    }
                }
                Some(Msg::Hint(at)) => {
                    // Never drop hints based on `db_stamp` equality: SQLite WAL files kept open by WpnUserService
                    // frequently write without updating NTFS metadata immediately.
                    if !paused && !ignore_until.is_some_and(|u| at < u) {
                        pending_hint = Some(at);
                    }
                }
                Some(Msg::Remove(id)) => {
                    if fake.is_some() {
                        fake_live.retain(|t| t.id != id);
                    } else if let Some(l) = &listener {
                        let _ = l.RemoveNotification(id);
                    }
                    active_ids.remove(&id);
                    cached_toasts.remove(&id);
                }
                Some(Msg::RemoveMany(ids)) => {
                    if fake.is_some() {
                        fake_live.retain(|t| !ids.contains(&t.id));
                    } else if let Some(l) = &listener {
                        for &id in &ids {
                            let _ = l.RemoveNotification(id);
                        }
                    }
                    for id in ids {
                        active_ids.remove(&id);
                        cached_toasts.remove(&id);
                    }
                }
                None => {
                    pending_hint = None;
                    let before = dir.as_deref().map(db_stamp);
                    let got = read_toasts(listener.as_ref(), fake, initialized, &mut fake_queue, &mut fake_live, &mut cached_toasts);
                    let after = dir.as_deref().map(db_stamp);
                    let now = Instant::now();
                    last_read = Some(now);
                    if matches!((before, after), (Some(a), Some(b)) if a != b) {
                        ignore_until = Some(now + ECHO_GUARD);
                    }
                    let live_ids = match got {
                        Ok(list) => {
                            if last_access != Some(true) {
                                last_access = Some(true);
                                callback(BannerEvent::Access(true));
                            }
                            list
                        }
                        Err(reason) => {
                            if last_access != Some(false) {
                                log::warn!("notifications (banner): listener unavailable ({reason})");
                                last_access = Some(false);
                                callback(BannerEvent::Access(false));
                            }
                            continue;
                        }
                    };
                    if !initialized {
                        for id in live_ids {
                            seen.insert(id);
                            active_ids.insert(id);
                        }
                        initialized = true;
                        continue;
                    }

                    let current_set: HashSet<u32> = live_ids.iter().copied().collect();
                    let vanished: Vec<u32> = active_ids.iter().copied().filter(|id| !current_set.contains(id)).collect();
                    if !vanished.is_empty() {
                        for &id in &vanished {
                            cached_toasts.remove(&id);
                        }
                        callback(BannerEvent::Vanished(vanished));
                    }
                    active_ids = current_set;

                    // Fast path: nothing new arrived -> skip grouping, sorting, and SQLite action lookups completely.
                    let mut newly_arrived: Vec<&Toast> = live_ids
                        .iter()
                        .filter(|id| !seen.contains(id))
                        .filter_map(|id| cached_toasts.get(id))
                        .collect();
                    if newly_arrived.is_empty() {
                        continue;
                    }

                    let toasts: Vec<Toast> = live_ids.iter().filter_map(|id| cached_toasts.get(id).cloned()).collect();
                    let groups = group(&toasts);
                    // Oldest new arrival first so the newest ends up on top.
                    newly_arrived.sort_by_key(|t| (t.created, t.id));

                    for t in newly_arrived {
                        seen.insert(t.id);
                        let key = app_group_key(t);
                        let group_ids: Vec<u32> = groups
                            .iter()
                            .find(|g| {
                                let gk = if g.app_id.trim().is_empty() { g.app.trim().to_lowercase() } else { g.app_id.trim().to_lowercase() };
                                gk == key
                            })
                            .map(|g| g.items.iter().map(|&i| toasts[i].id).collect())
                            .unwrap_or_else(|| vec![t.id]);
                        let links = dir.as_deref().map(|d| xml_actions::lookup_links(d, &t.title, &t.body)).unwrap_or_default();
                        callback(BannerEvent::Arrived(IncomingBanner {
                            toast: t.clone(),
                            links,
                            group_ids: group_ids.clone(),
                        }));
                        callback(BannerEvent::GroupIds { app_key: key, ids: group_ids });
                    }
                }
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("notifications (banner): thread did not start: {e}");
    }
    let quit = tx.clone();
    BannerWatch {
        tx,
        _watch: watch,
        _end: Subscription::new(move || {
            let _ = quit.send(Msg::Quit);
        }),
    }
}

/// Ensures the banner watcher never asks for permission (keeps the privacy contract of `toasts::mod`).
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_key_uses_app_id_when_present_else_name() {
        let a = Toast { id: 1, app_id: "App.Mail".into(), app: "Mail".into(), title: "".into(), body: "".into(), created: 0 };
        let b = Toast { id: 2, app_id: "".into(), app: "  Mail  ".into(), title: "".into(), body: "".into(), created: 0 };
        assert_eq!(app_group_key(&a), "app.mail");
        assert_eq!(app_group_key(&b), "mail");
    }

    #[test]
    fn never_requests_notification_consent_prompt() {
        let src = include_str!("banner.rs");
        assert!(!src.contains(concat!("RequestAccess", "Async")));
    }
}
