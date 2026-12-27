//! Hızlı Bakış (QuickLook): Boşluk ile açılan önizleme penceresi ve pencere yöneticisi.

pub mod app;
pub mod config;
pub mod geometry;
pub mod ipc;
pub mod trace;
pub mod lyrics;
pub mod stream;
pub mod system;
pub mod viewer;
pub mod viewers;
pub mod window;

use std::path::PathBuf;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::look::config::LookSettings;
use crate::settings::LookBackdrop;
use geometry::Rect;
use window::LookWindow;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShowOpts {
    pub topmost: bool,
    pub pin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenWindowKind {
    Image,
    Video,
    Audio,
    Other,
}

impl OpenWindowKind {
    pub fn from_path(path: &std::path::Path) -> Self {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if viewers::image::EXTENSIONS.contains(&ext.as_str()) {
            return Self::Image;
        }
        match ext.as_str() {
            "mp3" | "wav" | "flac" | "ogg" | "opus" | "m4a" | "aac" | "wma" | "aiff" | "aif" | "alac" | "mid" | "midi" => Self::Audio,
            "mp4" | "mkv" | "webm" | "avi" | "mov" | "wmv" | "m4v" | "flv" | "ts" | "m2ts" | "mts" | "mpg" | "mpeg" | "3gp" => Self::Video,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug)]
pub struct OpenWindowInfo {
    pub handle: WindowHandle<LookWindow>,
    pub hwnd: isize,
    pub path: PathBuf,
    pub title: SharedString,
    pub kind: OpenWindowKind,
    pub minimized: bool,
    pub pinned: bool,
}

/// Önizleme pencereleri: sabitlenmemiş tek bir etkin pencere ve sabitlenmişler.
#[derive(Default)]
pub struct LookManager {
    active: Option<WindowHandle<LookWindow>>,
    pinned: Vec<WindowHandle<LookWindow>>,
    /// Küçük resim/simge önbelleği (önizleme pencereleri paylaşır).
    images: Option<Entity<crate::image_cache::ImageCache>>,
}

impl Global for LookManager {}


fn rect(r: [f32; 4]) -> Rect {
    Rect { x: r[0], y: r[1], w: r[2], h: r[3] }
}

fn backdrop(s: &LookSettings) -> WindowBackgroundAppearance {
    // (opaque with "ClearType text" while rustyfiles' material is Solid)
    crate::theme::cleartype_material(match s.look_backdrop {
        LookBackdrop::Mica => WindowBackgroundAppearance::MicaBackdrop,
        LookBackdrop::Acrylic => WindowBackgroundAppearance::Blurred,
        LookBackdrop::Tabbed => WindowBackgroundAppearance::MicaAltBackdrop,
        LookBackdrop::None => WindowBackgroundAppearance::Opaque,
    })
}

/// The path in the platform's own separators. Windows: the shell's APIs cannot parse `C:/a/b` (properties and thumbnails came
/// back empty), so `/` becomes `\`. Elsewhere `\` is a letter of a name and `/` the separator: turning them made every file
/// "not found" on Linux (issue 2).
fn native(path: PathBuf) -> PathBuf {
    if cfg!(windows) { PathBuf::from(path.to_string_lossy().replace('/', "\\")) } else { path }
}

impl LookManager {
    fn global(cx: &mut App) -> &mut LookManager {
        cx.default_global::<LookManager>()
    }

    pub fn images(cx: &mut App) -> Entity<crate::image_cache::ImageCache> {
        if let Some(i) = &Self::global(cx).images {
            return i.clone();
        }
        let i = cx.new(crate::image_cache::ImageCache::new);
        Self::global(cx).images = Some(i.clone());
        i
    }

    /// Etkin pencere hâlâ açıksa onu günceller; kapanmışsa unutur.
    fn with_active<R>(cx: &mut App, f: impl FnOnce(&mut LookWindow, &mut Window, &mut Context<LookWindow>) -> R) -> Option<R> {
        let h = Self::global(cx).active?;
        match h.update(cx, f) {
            Ok(r) => Some(r),
            Err(_) => {
                Self::global(cx).active = None;
                Self::report_windows(cx);
                None
            }
        }
    }

    /// Kancaya kendi pencerelerimizi bildirir (öndeyken tuşlar geçerli olsun).
    fn report_windows(cx: &mut App) {
        let m = Self::global(cx);
        let handles: Vec<_> = m.active.iter().chain(m.pinned.iter()).copied().collect();
        let mut hwnds = Vec::new();
        let mut alive = Vec::new();
        for h in handles {
            if let Ok(hw) = h.read_with(cx, |v, _| v.hwnd) {
                hwnds.push(hw);
                alive.push(h);
            }
        }
        let m = Self::global(cx);
        m.pinned.retain(|h| alive.contains(h));
        if m.active.is_some_and(|h| !alive.contains(&h)) {
            m.active = None;
        }
        rf_win::look::hook::set_own_windows(hwnds);
    }

    pub fn show(path: PathBuf, opts: ShowOpts, cx: &mut App) {
        // Ensure LookSettings is lazily initialized when invoked from the main explorer process (e.g. context menu preview).
        let _ = config::get(cx);
        trace::start();
        let path = native(path);
        if opts.pin {
            Self::pin_current(cx);
        } else if Self::with_active(cx, |v, w, cx| {
            v.set_path(path.clone(), w, cx);
            if opts.topmost {
                v.set_topmost(true, cx);
            } else if !v.topmost {
                // Space asked for this preview again while it sat behind the main window (issue 3030): in front again
                rf_win::look::win::raise_without_focus(v.hwnd);
            }
        })
        .is_some()
        {
            return;
        }
        Self::open(path, opts, None, cx);
        if opts.pin {
            Self::pin_current(cx);
        }
    }

    /// Opens an independent floating media viewer window (e.g. from the context-menu preview).
    /// Always runs as a real taskbar/Dock window so minimizing docks it cleanly in the taskbar
    /// instead of floating at the bottom-left of the screen, and keeps existing audio/image
    /// viewers untouched so multiple media instances coexist smoothly.
    pub fn open_media_window(path: PathBuf, cx: &mut App) {
        let _ = config::get(cx);
        trace::start();
        let path = native(path);
        Self::prune_dead(cx);
        // If this exact file is already open in a viewer window, restore and focus it.
        let existing = {
            let m = Self::global(cx);
            m.active.iter().chain(m.pinned.iter()).copied().collect::<Vec<_>>()
        };
        for h in existing {
            if let Ok((same, hwnd)) = h.read_with(cx, |v, _| (v.path == path, v.hwnd))
                && same
            {
                rf_win::window::restore_and_focus(hwnd);
                cx.refresh_windows();
                return;
            }
        }
        let open_count = {
            let m = Self::global(cx);
            usize::from(m.active.is_some()) + m.pinned.len()
        };
        Self::open_ex(path, ShowOpts { topmost: false, pin: true }, None, true, open_count, cx);
        cx.refresh_windows();
    }

    pub fn prune_dead(cx: &mut App) {
        Self::report_windows(cx);
    }

    pub fn has_open_windows(cx: &App) -> bool {
        let Some(m) = cx.try_global::<LookManager>() else { return false };
        let any_active = m.active.is_some_and(|h| h.read_with(cx, |v, _| v.hwnd != 0).unwrap_or(false));
        any_active || m.pinned.iter().any(|h| h.read_with(cx, |v, _| v.hwnd != 0).unwrap_or(false))
    }

    pub fn open_windows(cx: &App) -> Vec<OpenWindowInfo> {
        let Some(m) = cx.try_global::<LookManager>() else { return Vec::new() };
        let mut out = Vec::new();
        for h in m.active.iter().chain(m.pinned.iter()).copied() {
            if let Ok((hwnd, path, title, pinned)) = h.read_with(cx, |v, _| (v.hwnd, v.path.clone(), v.title.clone(), v.pinned)) {
                if hwnd == 0 || !rf_win::window::exists(hwnd) {
                    continue;
                }
                let minimized = rf_win::window::is_minimized(hwnd);
                let kind = OpenWindowKind::from_path(&path);
                out.push(OpenWindowInfo { handle: h, hwnd, path, title, kind, minimized, pinned });
            }
        }
        out
    }

    pub fn focus_window(handle: WindowHandle<LookWindow>, cx: &mut App) {
        if let Ok(hwnd) = handle.read_with(cx, |v, _| v.hwnd) {
            rf_win::window::restore_and_focus(hwnd);
        } else {
            Self::prune_dead(cx);
        }
        cx.refresh_windows();
    }

    pub fn close_window(handle: WindowHandle<LookWindow>, cx: &mut App) {
        let _ = handle.update(cx, |_, window, _| window.remove_window());
        let m = Self::global(cx);
        if m.active == Some(handle) {
            m.active = None;
        }
        m.pinned.retain(|h| *h != handle);
        Self::report_windows(cx);
        cx.refresh_windows();
    }

    pub fn close_all_windows(cx: &mut App) {
        let handles: Vec<_> = {
            let m = Self::global(cx);
            let all: Vec<_> = m.active.take().into_iter().chain(m.pinned.drain(..)).collect();
            all
        };
        for h in handles {
            let _ = h.update(cx, |_, window, _| window.remove_window());
        }
        Self::report_windows(cx);
        cx.refresh_windows();
    }

    /// `other`: a second file, compared with `path` (see [`LookManager::compare`]).
    fn open(path: PathBuf, opts: ShowOpts, other: Option<PathBuf>, cx: &mut App) {
        Self::open_ex(path, opts, other, false, 0, cx);
    }

fn cascade_rect(mut r: Rect, work: Rect, cascade_index: usize) -> Rect {
    if cascade_index > 0 {
        let step = ((cascade_index % 8) as f32) * 28.0;
        let max_x = (work.x + work.w - r.w).max(work.x);
        let max_y = (work.y + work.h - r.h).max(work.y);
        r.x = (r.x + step).min(max_x);
        r.y = (r.y + step).min(max_y);
    }
    r
}

fn schedule_post_open_win32(hwnd: isize, show_in_taskbar: bool, topmost: bool, standalone_media: bool, cx: &mut App) {
    if hwnd == 0 {
        return;
    }
    // Run Win32 SetWindowPos / taskbar styling on the next foreground turn, strictly
    // outside any mutable App borrow (`open_window_sync` / `flush_effects`), so
    // synchronous WM_MOVE / WM_SIZE messages never hit `RefCell already borrowed`.
    cx.spawn(async move |cx| {
        rf_win::look::win::set_show_in_taskbar(hwnd, show_in_taskbar);
        if topmost {
            rf_win::look::win::set_topmost(hwnd, true);
        } else if standalone_media {
            rf_win::window::restore_and_focus(hwnd);
        } else {
            rf_win::look::win::raise_without_focus(hwnd);
        }
        let _ = cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

    fn open_ex(path: PathBuf, opts: ShowOpts, other: Option<PathBuf>, standalone_media: bool, cascade_index: usize, cx: &mut App) {
        let s = config::get(cx).clone();
        let work = rect(rf_win::look::win::work_area_at_cursor());
        // a file in a slow place (a network drive) opens off the UI thread, in the window (two compared files always do)
        let slow = other.is_none() && rf_win::drives::slow_to_read(&path);
        let (viewer, prepared): (Box<dyn viewer::Viewer>, _) = match &other {
            Some(o) => viewers::compare::open(&path, o, cx),
            None if slow => (Box::new(window::Opening), window::Opening::prepared(&path)),
            None => window::prepare_viewer(&path, cx),
        };
        let size = geometry::fit(prepared.preferred, work, prepared.fit_ratio);
        let r = Self::cascade_rect(geometry::first_rect(size, work), work, cascade_index);
        let topmost = if standalone_media { opts.topmost } else { opts.topmost || s.look_topmost };
        let focus = standalone_media || s.look_focus_on_open;
        let show_in_taskbar = standalone_media || s.look_show_in_taskbar;
        // imlecin monitörü: GPUI koordinatları o monitörün ölçeğiyle çevirsin (çok monitörlü, farklı DPI)
        let display_id = cx
            .displays()
            .into_iter()
            .find(|d| {
                let b = d.visible_bounds();
                (f32::from(b.origin.x) - work.x).abs() < 2.0 && (f32::from(b.origin.y) - work.y).abs() < 2.0
            })
            .map(|d| d.id());
        let options = WindowOptions {
            display_id,
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(r.x), px(r.y)), size: gpui_kit::size(px(r.w), px(r.h)) })),
            window_min_size: Some(gpui_kit::size(px(320.), px(180.))),
            window_background: backdrop(&s),
            focus,
            ..TitleBar::window_options()
        };
        // (a name of its own on Linux: the compositor's rules can float the preview instead of tiling it beside the list, issue 2)
        #[cfg(target_os = "linux")]
        let options = WindowOptions { app_id: Some("com.rustyfiles.directlook".into()), ..options };
        match cx.open_window_sync(options, move |window, cx| {
            cx.new(|cx| {
                let mut w = LookWindow::new(path, topmost, viewer, prepared, window, cx);
                w.other = other;
                if standalone_media {
                    w.pinned = true;
                }
                w
            })
        }) {
            Ok(h) => {
                let hwnd = h.read_with(cx, |v, _| v.hwnd).unwrap_or(0);
                Self::schedule_post_open_win32(hwnd, show_in_taskbar, topmost, standalone_media, cx);
                if standalone_media {
                    Self::global(cx).pinned.push(h);
                } else {
                    Self::global(cx).active = Some(h);
                }
                Self::report_windows(cx);
                if slow {
                    let _ = h.update(cx, |v, window, cx| v.load_in_background(true, window, cx));
                }
            }
            Err(e) => log::error!("look window: {e:#}"),
        }
    }

    /// Two files side by side (Space on two selected files in rustyfiles): in the open window,
    /// else in a new one.
    pub fn compare(left: PathBuf, right: PathBuf, cx: &mut App) {
        trace::start();
        let (left, right) = (native(left), native(right));
        if Self::with_active(cx, |v, w, cx| {
            v.set_pair(left.clone(), right.clone(), w, cx);
            if !v.topmost {
                rf_win::look::win::raise_without_focus(v.hwnd);
            }
        })
        .is_some()
        {
            return;
        }
        Self::open(left, ShowOpts::default(), Some(right), cx);
    }

    pub fn close(cx: &mut App) {
        Self::with_active(cx, |_, w, _| w.remove_window());
        Self::global(cx).active = None;
        Self::report_windows(cx);
    }

    pub fn reload(cx: &mut App) {
        Self::with_active(cx, |v, w, cx| v.reload(w, cx));
    }

    pub fn fullscreen(cx: &mut App) {
        Self::with_active(cx, |_, w, _| w.toggle_fullscreen());
    }

    /// Seçim değişti: açık pencere yeni dosyayı gösterir.
    pub fn switch(path: PathBuf, cx: &mut App) {
        let path = native(path);
        if Self::current_path(cx).as_ref() == Some(&path) {
            return;
        }
        Self::with_active(cx, |v, w, cx| v.set_path(path, w, cx));
    }

    pub fn run_and_close(cx: &mut App) {
        if let Some(p) = Self::current_path(cx) {
            rf_win::sta::run(move |_| {
                crate::open_rules_page::follow_file();
                if let Err(e) = rf_win::openrules::open(&p) {
                    log::warn!("look run: {e:#}");
                }
            });
        }
        Self::close(cx);
    }

    /// Etkin pencereyi sabitler: açık kalır, bir sonraki önizleme yeni pencere açar.
    pub fn pin_current(cx: &mut App) {
        let Some(h) = Self::global(cx).active.take() else { return };
        if h
            .update(cx, |v, _, cx| {
                v.pinned = true;
                cx.notify();
            })
            .is_ok()
        {
            Self::global(cx).pinned.push(h);
        }
        Self::report_windows(cx);
    }

    /// Toggles one window's pin: the active window becomes pinned (it stays on screen and the
    /// next preview opens a new window); a pinned window becomes the active one again, so the
    /// next preview reuses it instead of opening another (issue 2381: clicking the pin button
    /// on an already-pinned preview did nothing, because pinning only ever took the active
    /// window, and a pinned window is by then no longer the active one).
    pub fn toggle_pin(handle: AnyWindowHandle, cx: &mut App) {
        let Some(h) = handle.downcast::<LookWindow>() else { return };
        // one borrow of the manager for both slots `toggle_membership` moves between
        let m = Self::global(cx);
        if matches!(
            toggle_membership(&mut m.active, &mut m.pinned, h, |h: &WindowHandle<LookWindow>| h.window_id()),
            Toggle::Untracked
        ) {
            return;
        }
        // every tracked window's flag follows its slot: the toggled one, and the one the
        // active slot held a moment ago if unpinning pinned it in the toggled one's place
        let actives: Vec<_> = Self::global(cx).active.iter().copied().collect();
        let pinneds: Vec<_> = Self::global(cx).pinned.iter().copied().collect();
        for h in actives {
            let _ = h.update(cx, |v, _, cx| {
                v.pinned = false;
                cx.notify();
            });
        }
        for h in pinneds {
            let _ = h.update(cx, |v, _, cx| {
                v.pinned = true;
                cx.notify();
            });
        }
        Self::report_windows(cx);
    }

    pub fn is_visible(cx: &mut App) -> bool {
        Self::with_active(cx, |_, _, _| ()).is_some()
    }

    pub fn current_path(cx: &mut App) -> Option<PathBuf> {
        Self::with_active(cx, |v, _, _| v.path.clone())
    }
}

/// What a pin toggle did to a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Toggle {
    /// It was the active window; it is pinned now.
    Pinned,
    /// It was pinned; it is the active window now.
    Unpinned,
    /// The manager does not track this window; nothing changed.
    Untracked,
}

/// Moves `handle` between the active slot and the pinned list: the active window becomes
/// pinned, a pinned window becomes active again (the window that held the active slot by
/// then is pinned in its place, so no live preview is ever dropped from tracking — issue
/// 2381). `id_of` reads a window's identity off its handle, which keeps this testable with
/// plain values.
fn toggle_membership<H, I>(active: &mut Option<H>, pinned: &mut Vec<H>, handle: H, id_of: impl Fn(&H) -> I) -> Toggle
where
    H: Copy + PartialEq,
    I: PartialEq,
{
    let id = id_of(&handle);
    if let Some(pos) = pinned.iter().position(|h| id_of(h) == id) {
        pinned.remove(pos);
        // the slot's current holder is pinned in its place, unless it is this same window
        if let Some(old) = active.take() {
            if id_of(&old) != id {
                pinned.push(old);
            }
        }
        *active = Some(handle);
        return Toggle::Unpinned;
    }
    if active.is_some_and(|h| id_of(&h) == id) {
        pinned.push(handle);
        *active = None;
        return Toggle::Pinned;
    }
    Toggle::Untracked
}

#[cfg(test)]
mod tests {
    use super::{Toggle, toggle_membership};

    fn id(n: &u64) -> u64 {
        *n
    }

    #[test]
    fn pinning_twice_unpins_the_same_window() {
        // issue 2381: pin, then click the pin button again on the pinned preview
        let (mut active, mut pinned) = (Some(1u64), Vec::new());
        assert_eq!(toggle_membership(&mut active, &mut pinned, 1, id), Toggle::Pinned);
        assert_eq!((active, pinned.as_slice()), (None, [1].as_slice()));
        assert_eq!(toggle_membership(&mut active, &mut pinned, 1, id), Toggle::Unpinned);
        assert_eq!((active, pinned.as_slice()), (Some(1), [].as_slice()));
    }

    #[test]
    fn unpinning_a_pinned_window_pins_the_active_one_in_its_place() {
        let (mut active, mut pinned) = (Some(2u64), vec![1u64]);
        assert_eq!(toggle_membership(&mut active, &mut pinned, 1, id), Toggle::Unpinned);
        assert_eq!((active, pinned.as_slice()), (Some(1), [2].as_slice()));
    }

    #[test]
    fn a_window_the_manager_does_not_track_changes_nothing() {
        let (mut active, mut pinned) = (Some(2u64), vec![1u64]);
        assert_eq!(toggle_membership(&mut active, &mut pinned, 9, id), Toggle::Untracked);
        assert_eq!((active, pinned.as_slice()), (Some(2), [1].as_slice()));
    }

    #[test]
    fn open_window_kind_classifies_media_extensions_and_cascades_within_work_area() {
        use super::{LookManager, OpenWindowKind, Rect};
        use std::path::Path;
        assert_eq!(OpenWindowKind::from_path(Path::new("photo.PNG")), OpenWindowKind::Image);
        assert_eq!(OpenWindowKind::from_path(Path::new("song.mp3")), OpenWindowKind::Audio);
        assert_eq!(OpenWindowKind::from_path(Path::new("clip.MP4")), OpenWindowKind::Video);
        assert_eq!(OpenWindowKind::from_path(Path::new("readme.txt")), OpenWindowKind::Other);

        let work = Rect { x: 0.0, y: 0.0, w: 1000.0, h: 700.0 };
        let base = Rect { x: 200.0, y: 150.0, w: 500.0, h: 400.0 };
        let r0 = LookManager::cascade_rect(base, work, 0);
        let r1 = LookManager::cascade_rect(base, work, 1);
        let r_clamped = LookManager::cascade_rect(Rect { x: 490.0, y: 290.0, w: 500.0, h: 400.0 }, work, 5);
        assert_eq!((r0.x, r0.y), (200.0, 150.0));
        assert_eq!((r1.x, r1.y), (228.0, 178.0));
        assert!(r_clamped.x + r_clamped.w <= work.x + work.w + 0.1);
        assert!(r_clamped.y + r_clamped.h <= work.y + work.h + 0.1);
    }
}
