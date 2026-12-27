//! 1-second hover name tooltip for taskbar / dock app icons (pinned, running, places, and left-island launchers).
//!
//! Never activated (`WS_EX_NOACTIVATE` via `island::make_popup`), opens cleanly above the dock glass
//! (or above the hover preview when one is already open for a running app), and disappears immediately
//! when the pointer leaves, clicks, drags, or a dock panel opens.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::*;
use rf_win::dock::island;
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;
use rf_win::dock::tray_tip as rules;

use super::backdrop::IslandGlass;
use super::host;
use super::popup_win;
use crate::glass_watch::{self, PopupGlass};

/// Dwell time before showing the app name label over a hovered dock icon (> 1 second).
const DWELL: Duration = Duration::from_millis(1_000);
/// Pointer-leave guard cadence while visible.
const LOOK_EVERY: Duration = Duration::from_millis(100);
const TEXT_PX: f32 = 12.0;

#[derive(Clone)]
pub struct Anchor {
    pub key: String,
    pub text: String,
    pub anchor_x: f32,
    pub icon_rect: Rect,
    pub glass: Rc<RefCell<IslandGlass>>,
}

struct Made {
    handle: WindowHandle<DockTipView>,
    hwnd: isize,
}

struct DockTipHost {
    anchor: Option<Anchor>,
    shown_key: Option<String>,
    made: Option<Made>,
    timer: Option<Task<()>>,
    looker: Option<Task<()>>,
    shown: bool,
    generation: u64,
}

impl Global for DockTipHost {}

fn host_g(cx: &mut App) -> &mut DockTipHost {
    if !cx.has_global::<DockTipHost>() {
        cx.set_global(DockTipHost {
            anchor: None,
            shown_key: None,
            made: None,
            timer: None,
            looker: None,
            shown: false,
            generation: 0,
        });
    }
    cx.global_mut::<DockTipHost>()
}

/// Pointer entered a dock icon (`Some(anchor)`) or left it (`None`).
pub fn hover(anchor: Option<Anchor>, cx: &mut App) {
    let Some(a) = anchor.filter(|a| !a.text.trim().is_empty()) else {
        dismiss(cx);
        return;
    };
    let same = cx
        .try_global::<DockTipHost>()
        .and_then(|h| h.anchor.as_ref())
        .is_some_and(|cur| cur.key == a.key && cur.text == a.text);
    if same {
        return;
    }
    if cx.try_global::<DockTipHost>().is_some_and(|h| h.shown) {
        hide_window(cx);
    }
    let key = a.key.clone();
    let generation = {
        let h = host_g(cx);
        h.generation += 1;
        h.anchor = Some(a);
        h.timer = None;
        h.generation
    };
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(DWELL).await;
        cx.update(|cx| show_now(&key, generation, cx));
    });
    host_g(cx).timer = Some(task);
}

/// Immediately cancels any pending dwell timer and hides the tooltip if visible.
pub fn dismiss(cx: &mut App) {
    if !cx.has_global::<DockTipHost>() {
        return;
    }
    {
        let h = host_g(cx);
        h.generation += 1;
        h.anchor = None;
        h.timer = None;
    }
    hide_window(cx);
}

pub fn window_ids(cx: &App) -> Vec<WindowId> {
    cx.try_global::<DockTipHost>()
        .and_then(|h| h.made.as_ref().map(|m| m.handle.window_id()))
        .into_iter()
        .collect()
}

pub fn shutdown(cx: &mut App) {
    if !cx.has_global::<DockTipHost>() {
        return;
    }
    let host = cx.remove_global::<DockTipHost>();
    if let Some(m) = host.made {
        let _ = m.handle.update(cx, |v, window, cx| {
            v.on_hidden(cx);
            window.remove_window();
        });
    }
}

fn hide_window(cx: &mut App) {
    let Some((handle, hwnd)) = cx.try_global::<DockTipHost>().and_then(|h| {
        if !h.shown {
            return None;
        }
        h.made.as_ref().map(|m| (m.handle, m.hwnd))
    }) else {
        return;
    };
    {
        let h = host_g(cx);
        h.shown = false;
        h.shown_key = None;
        h.looker = None;
        h.generation += 1;
    }
    cx.spawn(async move |cx| {
        geo::hide(hwnd);
        cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.on_hidden(cx));
        });
    })
    .detach();
}

fn ensure_window(island_glass: &Rc<RefCell<IslandGlass>>, cx: &mut App) -> Option<(WindowHandle<DockTipView>, isize)> {
    if let Some(m) = cx.try_global::<DockTipHost>().and_then(|h| h.made.as_ref()) {
        return Some((m.handle, m.hwnd));
    }
    let (scale, _, glass) = popup_win::anchor_basis(cx)?;
    let display = cx.primary_display().map(|d| d.id());
    let isl = island_glass.clone();
    let initial = rules::size(0.0, 1);
    let handle = popup_win::open_hidden(initial, display, glass, scale, dismiss, move |_, _| DockTipView::new(isl), cx)?;
    let hwnd = handle
        .update(cx, |v, window, _| {
            let h = crate::look::window::hwnd_of(window);
            v.hwnd = h;
            h
        })
        .ok()
        .filter(|h| *h != 0)?;
    if let Err(e) = island::make_popup(hwnd) {
        log::warn!("dock_tip: cannot style tooltip window: {e:#}");
    }
    host_g(cx).made = Some(Made { handle, hwnd });
    Some((handle, hwnd))
}

fn show_now(key: &str, generation: u64, cx: &mut App) {
    let Some(anchor) = cx
        .try_global::<DockTipHost>()
        .filter(|h| h.generation == generation)
        .and_then(|h| h.anchor.clone())
        .filter(|a| a.key == key)
    else {
        return;
    };
    if host::is_fullscreen(cx) || super::panel::is_open(cx) {
        dismiss(cx);
        return;
    }
    let Some((scale, work, _)) = popup_win::anchor_basis(cx) else { return };
    let Some((handle, hwnd)) = ensure_window(&anchor.glass, cx) else { return };
    let (width, lines) = handle
        .update(cx, |_, window, _| measure(&anchor.text, window))
        .ok()
        .flatten()
        .unwrap_or((120.0, 1));
    let size = rules::size(width, lines);
    let preview_top = super::hover_preview::open_rect(cx).map(|r| r.top);
    let clear_top = preview_top.map_or(anchor.icon_rect.top, |pt| pt.min(anchor.icon_rect.top));
    let rect = if host::vertical(cx) {
        rf_win::dock::preview::beside_icon(
            anchor.anchor_x.round() as i32,
            anchor.icon_rect.left,
            size,
            scale,
            host::side_size_on(host::active(cx), cx),
            work,
        )
    } else {
        rules::rect(anchor.anchor_x.round() as i32, clear_top, anchor.icon_rect.bottom, size, scale, work)
    };
    let dark = anchor.glass.borrow().dark();
    let text = anchor.text.clone();
    let _ = handle.update(cx, |v, _, cx| v.set_text(text, anchor.glass.clone(), cx));
    {
        let h = host_g(cx);
        h.shown = true;
        h.shown_key = Some(anchor.key.clone());
    }
    let icon_rect = anchor.icon_rect;
    cx.spawn(async move |cx| {
        let _ = handle.update(cx, |_, window, _| window.refresh());
        cx.background_executor().timer(Duration::from_millis(16)).await;
        if cx.update(|cx| cx.try_global::<DockTipHost>().is_none_or(|h| h.generation != generation)) {
            return;
        }
        rf_win::window::set_dark_mode(hwnd, dark);
        geo::show_at(hwnd, rect);
        cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.on_shown(dark, cx));
            start_looking(generation, icon_rect, cx);
        });
    })
    .detach();
}

fn measure(text: &str, window: &Window) -> Option<(f32, usize)> {
    let text: SharedString = text.to_string().into();
    let run = window.text_style().to_run(text.len());
    window
        .text_system()
        .shape_text(text, px(TEXT_PX), &[run], Some(px(rules::MAX_TEXT_W)), None)
        .ok()
        .map(|lines| {
            (
                lines.iter().map(|l| f32::from(l.width())).fold(0.0, f32::max),
                lines.iter().map(|l| l.wrap_boundaries().len() + 1).sum(),
            )
        })
}

fn start_looking(generation: u64, icon: Rect, cx: &mut App) {
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(LOOK_EVERY).await;
            if !cx.update(|cx| look_once(generation, icon, cx)) {
                break;
            }
        }
    });
    if cx.try_global::<DockTipHost>().is_some_and(|h| h.generation == generation) {
        host_g(cx).looker = Some(task);
    }
}

fn look_once(generation: u64, icon: Rect, cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<DockTipHost>() else { return false };
    if !h.shown || h.generation != generation {
        return false;
    }
    if host::is_fullscreen(cx) || super::panel::is_open(cx) {
        dismiss(cx);
        return false;
    }
    if geo::cursor().is_some_and(|c| rules::pointer_off(c, icon)) {
        dismiss(cx);
        return false;
    }
    true
}

pub struct DockTipView {
    island: Rc<RefCell<IslandGlass>>,
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    text: SharedString,
}

impl DockTipView {
    fn new(island: Rc<RefCell<IslandGlass>>) -> Self {
        DockTipView {
            island,
            hwnd: 0,
            popup: None,
            _watch: None,
            shown: false,
            text: SharedString::default(),
        }
    }

    fn set_text(&mut self, text: String, island: Rc<RefCell<IslandGlass>>, cx: &mut Context<Self>) {
        self.island = island;
        self.text = text.into();
        self.shown = true;
        cx.notify();
    }

    fn on_shown(&mut self, dark: bool, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            self.popup = Some(PopupGlass::start_dock_panel(self.hwnd, dark));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        cx.notify();
    }

    fn on_hidden(&mut self, cx: &mut Context<Self>) {
        self.popup = None;
        self._watch = None;
        self.shown = false;
        self.text = SharedString::default();
        cx.notify();
    }
}

impl Render for DockTipView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown {
            return div().size_full().into_any_element();
        }
        let (pal, _) = host::frame_palette(&self.island, window);
        let dark = pal.mix < 0.5;
        let fill = glass_watch::dock_panel_fill(dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let lines = rules::lines_in_height(f32::from(window.viewport_size().height));
        div()
            .size_full()
            .bg(fill)
            .text_color(pal.text().hsla())
            .text_size(px(TEXT_PX))
            .font_weight(FontWeight::MEDIUM)
            .px(px(rules::PAD_X))
            .py(px(rules::PAD_Y))
            .child(
                div()
                    .w_full()
                    .line_height(px(rules::LINE_H))
                    .line_clamp(lines)
                    .text_ellipsis()
                    .child(self.text.clone()),
            )
            .into_any_element()
    }
}
