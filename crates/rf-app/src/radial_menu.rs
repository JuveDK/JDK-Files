//! Customizable Sci-Fi HUD Radial Menu (360° & adaptive edge/corner fan, up to 3 concentric rings).
//!
//! Powered by pure polar geometry from [`rf_core::radial`] and rendered natively via GPUI
//! vector paths (`PathBuilder` + transparent `PopUp` window). Supports full user customization:
//! icon count (`6..=36`), HUD scale, icon size, backdrop style (floating, semi-transparent full
//! disc/fan, full Sci-Fi HUD sectors + ticks, solid), independent icon/ring/backdrop colors &
//! opacities, bidirectional open & reverse-close ring-locking animations, and per-action filtering.

use std::f32::consts::TAU;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::Icon;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use rf_core::radial::{HitResult, RadialLayout, RadialShape, ScreenRect};

use crate::fluent_menu::{Item, Menu, MenuIcon, Quick, Run, Sub};
use crate::settings::Settings;
use crate::theme::Palette;

const HOVER_LIFT_PX: f32 = 3.5;

/// Backdrop rendering style for the radial HUD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadialBackdrop {
    SemiTransparent,
    SciFi,
    None,
    Solid,
}

impl RadialBackdrop {
    pub fn from_setting(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scifi" | "sci_fi" | "hud" => Self::SciFi,
            "none" | "floating" | "icons" => Self::None,
            "solid" => Self::Solid,
            _ => Self::SemiTransparent,
        }
    }
}

/// Open / reverse-close animation mode for the radial HUD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadialAnim {
    /// Concentric rings rotate in alternating directions and expand until locking into place;
    /// closing plays the exact reverse (unlocking, counter-rotating, retracting).
    RingLock,
    /// Smooth radial zoom in / zoom out without rotation.
    Zoom,
    /// Inner-to-outer ring cascade on open; outer-to-inner reverse on close.
    Cascade,
    /// Instant open and close without motion.
    Off,
}

impl RadialAnim {
    pub fn from_setting(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zoom" => Self::Zoom,
            "cascade" => Self::Cascade,
            "off" | "none" => Self::Off,
            _ => Self::RingLock,
        }
    }
}

/// Icon rendering style for the radial HUD.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadialIconStyle {
    /// JDK-Files multicolor semantic palette (gold folders, blue edit, red delete, cyan terminal, etc.).
    ProjectColors,
    /// Windows 11 native Segoe Fluent Icons tinted with Windows Explorer colors.
    WindowsFluent,
    /// Full-color Windows shell bitmaps (`shell32.dll` / `imageres.dll` / `zipfldr.dll`), falling back to Windows Fluent.
    WindowsShell,
    /// Active project Freedesktop icon pack (`%APPDATA%\rustyfiles\icon-themes`), falling back to `ProjectColors`.
    IconPack,
    /// Single theme accent (or user-selected fixed color) across icons.
    ThemeMono,
}

impl RadialIconStyle {
    pub fn from_setting(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "windows" | "windows_fluent" | "fluent" => Self::WindowsFluent,
            "windows_shell" | "shell32" | "win_classic" => Self::WindowsShell,
            "icon_pack" | "pack" | "project_pack" => Self::IconPack,
            "theme" | "mono" | "accent" => Self::ThemeMono,
            _ => Self::ProjectColors,
        }
    }
}

/// Resolved runtime configuration snapshot read from [`Settings`].
#[derive(Clone, Debug)]
struct RadialConfig {
    max_icons: usize,
    scale: f32,
    icon_size: f32,
    icon_style: RadialIconStyle,
    backdrop: RadialBackdrop,
    bg_opacity: f32,
    ring_opacity: f32,
    icon_color: Option<Hsla>,
    ring_color: Option<Hsla>,
    bg_color: Option<Hsla>,
    anim: RadialAnim,
    anim_ms: f32,
    show_labels: bool,
    show_quick: bool,
    show_submenus: bool,
    show_more: bool,
}

impl RadialConfig {
    fn from_settings(s: &Settings) -> Self {
        Self {
            max_icons: usize::from(s.radial_max_icons.clamp(6, 36)),
            scale: (f32::from(s.radial_scale.clamp(65, 140)) / 100.0).clamp(0.65, 1.40),
            icon_size: f32::from(s.radial_icon_size.clamp(14, 32)),
            icon_style: RadialIconStyle::from_setting(&s.radial_icon_style),
            backdrop: RadialBackdrop::from_setting(&s.radial_backdrop),
            bg_opacity: f32::from(s.radial_bg_opacity.min(100)) / 100.0,
            ring_opacity: f32::from(s.radial_ring_opacity.min(100)) / 100.0,
            icon_color: parse_hex_hsla(&s.radial_icon_color),
            ring_color: parse_hex_hsla(&s.radial_ring_color),
            bg_color: parse_hex_hsla(&s.radial_bg_color),
            anim: RadialAnim::from_setting(&s.radial_anim),
            anim_ms: f32::from(s.radial_anim_ms.clamp(100, 500)),
            show_labels: s.radial_show_labels,
            show_quick: s.radial_show_quick,
            show_submenus: s.radial_show_submenus,
            show_more: s.radial_show_more,
        }
    }
}

/// Per-ring transform computed for both open and reverse-close animations.
#[derive(Clone, Copy, Debug)]
struct RingMotion {
    scale: f32,
    angle_offset: f32,
    alpha: f32,
}

/// Visual icon inside a radial HUD sector.
#[derive(Clone)]
pub enum RadialIcon {
    Lucide(L),
    Tinted(L, Hsla),
    Image(Arc<RenderImage>),
    Dot(Hsla),
    None,
}

impl From<MenuIcon> for RadialIcon {
    fn from(icon: MenuIcon) -> Self {
        match icon {
            MenuIcon::Lucide(l) => Self::Lucide(l),
            MenuIcon::Tinted(l, c) => Self::Tinted(l, c),
            MenuIcon::Image(img) => Self::Image(img),
            MenuIcon::Dot(c) => Self::Dot(c),
            MenuIcon::Mask(_) | MenuIcon::None => Self::None,
        }
    }
}

/// Action invoked when the user clicks a radial sector.
#[derive(Clone)]
pub enum RadialAction {
    /// Runs an action targeting the originating window (context menu).
    OnWindow(Run),
    /// Runs an app-level action (e.g. activate/launch a taskbar app).
    Global(Rc<dyn Fn(&mut App)>),
    /// Opens a nested radial page (submenu or overflow page).
    Nested(Rc<Vec<RadialEntry>>),
    /// Switches immediately to the classic full context menu list.
    FallbackList,
    /// No-op action used by Settings demo preview.
    DemoNoop,
}

/// One interactive entry placed in a radial HUD sector.
#[derive(Clone)]
pub struct RadialEntry {
    pub label: SharedString,
    pub short_label: SharedString,
    pub icon: RadialIcon,
    pub running: bool,
    pub active_window: bool,
    pub enabled: bool,
    pub action: RadialAction,
}

impl RadialEntry {
    pub fn taskbar_app(
        label: impl Into<SharedString>,
        icon: Option<Arc<RenderImage>>,
        running: bool,
        active_window: bool,
        on_click: impl Fn(&mut App) + 'static,
    ) -> Self {
        let full: SharedString = label.into();
        let short = compact_label(&full, 11);
        Self {
            label: full,
            short_label: short,
            icon: icon.map(RadialIcon::Image).unwrap_or(RadialIcon::Lucide(L::LayoutGrid)),
            running,
            active_window,
            enabled: true,
            action: RadialAction::Global(Rc::new(on_click)),
        }
    }
}

fn compact_label(text: &str, max_chars: usize) -> SharedString {
    let trimmed = text.trim();
    let count = trimmed.chars().count();
    if count <= max_chars {
        return SharedString::from(trimmed.to_string());
    }
    let cut: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    SharedString::from(format!("{cut}…"))
}

#[derive(Clone, Copy)]
enum RadialHostState {
    Opening { origin: Option<AnyWindowHandle> },
    Open { popup: AnyWindowHandle, origin: Option<AnyWindowHandle> },
}

struct RadialHost(Option<RadialHostState>);
impl Global for RadialHost {}

#[cfg(windows)]
fn set_keep_active_look(on: bool) {
    gpui_platform_windows::KEEP_ACTIVE_LOOK.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(not(windows))]
fn set_keep_active_look(_on: bool) {}

#[cfg(windows)]
fn front_is_ours_or_none() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: Read-only Win32 queries for the current foreground window and its owning PID.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return true;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        pid == windows::Win32::System::Threading::GetCurrentProcessId()
    }
}

#[cfg(not(windows))]
fn front_is_ours_or_none() -> bool {
    true
}

/// Whether a radial HUD menu popup is currently opening or open.
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<RadialHost>().and_then(|h| h.0).is_some()
}

/// Whether an open radial HUD menu popup belongs to `window`.
pub fn is_open_for(window: WindowId, cx: &App) -> bool {
    cx.try_global::<RadialHost>()
        .and_then(|h| h.0)
        .and_then(|s| match s {
            RadialHostState::Opening { origin } | RadialHostState::Open { origin, .. } => origin,
        })
        .is_some_and(|h| h.window_id() == window)
}

/// Immediately closes and removes any currently open radial HUD menu popup.
pub fn close(cx: &mut App) {
    let state = cx.try_global::<RadialHost>().and_then(|h| h.0);
    cx.set_global(RadialHost(None));
    if !crate::fluent_menu::is_open(cx) {
        set_keep_active_look(false);
    }
    if let Some(RadialHostState::Open { popup, .. }) = state {
        cx.defer(move |cx| {
            let _ = popup.update(cx, |_, window, _| window.remove_window());
        });
    }
}

fn close_if_same(target: WindowId, cx: &mut App) {
    let current = cx.try_global::<RadialHost>().and_then(|h| h.0);
    if matches!(current, Some(RadialHostState::Open { popup, .. }) if popup.window_id() == target) {
        cx.set_global(RadialHost(None));
        if !crate::fluent_menu::is_open(cx) {
            set_keep_active_look(false);
        }
    }
}

fn finish_close(
    target: WindowId,
    origin: Option<AnyWindowHandle>,
    restore_before: Option<Vec<WindowId>>,
    cx: &mut App,
) {
    close_if_same(target, cx);
    let (Some(origin), Some(before)) = (origin, restore_before) else {
        return;
    };
    // Two-step defer: runs after deferred `OnWindow` actions (e.g. Copy, OpenInNewWindow) have
    // executed so we never steal focus back from a newly opened window or submenu.
    cx.defer(move |cx| {
        cx.defer(move |cx| {
            if crate::fluent_menu::is_open(cx) || !front_is_ours_or_none() {
                return;
            }
            let now: Vec<WindowId> = cx.windows().into_iter().map(|w| w.window_id()).collect();
            if now.iter().any(|id| !before.contains(id)) {
                return;
            }
            let hwnd = origin
                .update(cx, |_, window, _| {
                    window.refresh();
                    crate::look::window::hwnd_of(window)
                })
                .unwrap_or(0);
            if hwnd != 0 {
                cx.spawn(async move |_| rf_win::window::bring_to_front_quietly(hwnd)).detach();
            }
        });
    });
}

/// Converts a [`fluent_menu::Menu`] into radial entries applying user filters (`radial_show_quick`,
/// `radial_show_submenus`, `radial_show_more`, `radial_max_icons`, `radial_hidden_icons`).
pub fn entries_from_context_menu(
    menu: &Menu,
    max_slots: usize,
    has_fallback: bool,
    show_quick: bool,
    show_submenus: bool,
    show_more: bool,
    hidden_keys: &[String],
) -> Vec<RadialEntry> {
    let mut raw: Vec<RadialEntry> = Vec::new();
    if show_quick {
        for q in &menu.quick {
            let e = entry_from_quick(q);
            if !is_action_hidden(&e.label, hidden_keys) {
                raw.push(e);
            }
        }
    }
    for item in &menu.items {
        collect_item(item, show_submenus, hidden_keys, &mut raw);
    }
    if raw.is_empty() {
        return raw;
    }
    let reserve_more = has_fallback && show_more && (raw.len() > max_slots || raw.len() >= 6);
    let limit = if reserve_more { max_slots.saturating_sub(1).max(1) } else { max_slots };
    let mut out: Vec<RadialEntry> = raw.into_iter().take(limit).collect();
    if reserve_more {
        out.push(RadialEntry {
            label: SharedString::from("Lista completa"),
            short_label: SharedString::from("Más…"),
            icon: RadialIcon::Lucide(L::Ellipsis),
            running: false,
            active_window: false,
            enabled: true,
            action: RadialAction::FallbackList,
        });
    }
    out
}

fn entry_from_quick(q: &Quick) -> RadialEntry {
    RadialEntry {
        label: q.tip.clone(),
        short_label: compact_label(&q.tip, 11),
        icon: RadialIcon::Lucide(q.icon),
        running: false,
        active_window: false,
        enabled: q.enabled,
        action: RadialAction::OnWindow(q.run.clone()),
    }
}

fn collect_item(item: &Item, show_submenus: bool, hidden_keys: &[String], out: &mut Vec<RadialEntry>) {
    match item {
        Item::Action { label, icon, enabled, run, .. } if !is_action_hidden(label, hidden_keys) => {
            out.push(RadialEntry {
                label: label.clone(),
                short_label: compact_label(label, 12),
                icon: icon.clone().into(),
                running: false,
                active_window: false,
                enabled: *enabled,
                action: RadialAction::OnWindow(run.clone()),
            });
        }
        Item::Sub { label, icon, items, click, .. } if show_submenus && !is_action_hidden(label, hidden_keys) => {
            collect_sub_item(label, icon, items, click, hidden_keys, out);
        }
        Item::Pair { left, right } => {
            for half in [left, right] {
                if !is_action_hidden(&half.label, hidden_keys) {
                    out.push(RadialEntry {
                        label: half.label.clone(),
                        short_label: compact_label(&half.label, 11),
                        icon: RadialIcon::Lucide(half.icon),
                        running: false,
                        active_window: false,
                        enabled: true,
                        action: RadialAction::OnWindow(half.run.clone()),
                    });
                }
            }
        }
        Item::Preview(prev) if !is_action_hidden(&prev.title, hidden_keys) => {
            out.push(RadialEntry {
                label: prev.title.clone(),
                short_label: SharedString::from("Vista previa"),
                icon: prev.thumb.clone().map(RadialIcon::Image).unwrap_or(RadialIcon::Lucide(L::Eye)),
                running: false,
                active_window: false,
                enabled: true,
                action: RadialAction::OnWindow(prev.run.clone()),
            });
        }
        _ => {}
    }
}

fn collect_sub_item(
    label: &SharedString,
    icon: &MenuIcon,
    items: &Sub,
    click: &Option<Run>,
    hidden_keys: &[String],
    out: &mut Vec<RadialEntry>,
) {
    let nested = match items {
        Sub::Items(list) => {
            let mut sub_entries = Vec::new();
            for child in list.iter() {
                collect_item(child, true, hidden_keys, &mut sub_entries);
            }
            (!sub_entries.is_empty()).then(|| Rc::new(sub_entries))
        }
        Sub::Pending { .. } => None,
    };
    let action = if let Some(children) = nested {
        RadialAction::Nested(children)
    } else if let Some(run) = click {
        RadialAction::OnWindow(run.clone())
    } else {
        RadialAction::FallbackList
    };
    out.push(RadialEntry {
        label: label.clone(),
        short_label: compact_label(label, 12),
        icon: icon.clone().into(),
        running: false,
        active_window: false,
        enabled: true,
        action,
    });
}

/// Checks whether an action label matches any user-hidden keyword (ES/EN/TR aliases included).
pub fn is_action_hidden(label: &str, hidden_keys: &[String]) -> bool {
    if hidden_keys.is_empty() {
        return false;
    }
    let lower = label.to_ascii_lowercase();
    for key in hidden_keys {
        let k = key.trim().to_ascii_lowercase();
        if k.is_empty() {
            continue;
        }
        if matches_action_alias(&lower, &k) {
            return true;
        }
    }
    false
}

fn matches_action_alias(label_lower: &str, key: &str) -> bool {
    let aliases: &[&str] = match key {
        "cut" => &["cortar", "cut", "kes"],
        "copy" => &["copiar", "copy", "kopyala"],
        "paste" => &["pegar", "paste", "yapıştır", "yapistir"],
        "rename" => &["renombrar", "cambiar nombre", "rename", "yeniden adlandır"],
        "delete" => &["eliminar", "borrar", "delete", "sil"],
        "properties" => &["propiedades", "properties", "özellikler", "ozellikler"],
        "terminal" => &["terminal", "powershell", "cmd", "consola"],
        "compress" => &["comprimir", "extraer", "compress", "archive", "zip", "sıkıştır"],
        "share" => &["compartir", "share", "paylaş", "paylas"],
        "copy_path" => &["copiar ruta", "copy path", "yolu kopyala", "ruta"],
        _ => &[key],
    };
    if key == "copy" && aliases_match(label_lower, &["copiar ruta", "copy path", "yolu kopyala"]) {
        return false;
    }
    aliases_match(label_lower, aliases)
}

fn aliases_match(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

/// Opens the Sci-Fi HUD Radial Menu for a JDK-Files context menu at screen coordinates `(cursor_x, cursor_y)`.
#[allow(clippy::too_many_arguments)]
pub fn open_context_menu(
    menu: Menu,
    cursor_x: f32,
    cursor_y: f32,
    screen: ScreenRect,
    display: Option<DisplayId>,
    origin_window: AnyWindowHandle,
    fallback_list: Option<Rc<dyn Fn(&mut App)>>,
    cx: &mut App,
) -> bool {
    let settings = cx.global::<Settings>();
    let cfg = RadialConfig::from_settings(settings);
    let hidden = settings.radial_hidden_icons.clone();
    let max_slots = cfg.max_icons;
    let entries = entries_from_context_menu(
        &menu,
        max_slots,
        fallback_list.is_some(),
        cfg.show_quick,
        cfg.show_submenus,
        cfg.show_more,
        &hidden,
    );
    if entries.is_empty() {
        return false;
    }
    open_popup(
        entries,
        SharedString::from("MENÚ"),
        cursor_x,
        cursor_y,
        screen,
        display,
        false,
        Some(origin_window),
        fallback_list,
        cx,
    )
}

/// Opens (or toggles closed) the global 3-ring Taskbar Apps Radial HUD at `(cursor_x, cursor_y)`.
pub fn open_taskbar_apps(
    entries: Vec<RadialEntry>,
    cursor_x: f32,
    cursor_y: f32,
    screen: ScreenRect,
    display: Option<DisplayId>,
    cx: &mut App,
) -> bool {
    if is_open(cx) {
        close(cx);
        return false;
    }
    if entries.is_empty() {
        return false;
    }
    open_popup(
        entries,
        SharedString::from("APPS"),
        cursor_x,
        cursor_y,
        screen,
        display,
        true,
        None,
        None,
        cx,
    )
}

/// Opens a live interactive demo radial HUD centered in `window` so the user can preview
/// colors, backdrop, scale, icon size, count, and open/reverse-close animations directly from Settings.
pub fn open_demo_preview(window: &mut Window, cx: &mut App) {
    let settings = cx.global::<Settings>();
    let cfg = RadialConfig::from_settings(settings);
    let hidden = settings.radial_hidden_icons.clone();
    let demo_specs: &[(&str, L)] = &[
        ("Cortar", L::Scissors),
        ("Copiar", L::Copy),
        ("Pegar", L::Clipboard),
        ("Renombrar", L::Pencil),
        ("Eliminar", L::Trash),
        ("Abrir", L::FolderOpen),
        ("Vista previa", L::Eye),
        ("Nueva carpeta", L::FolderPlus),
        ("Terminal", L::Terminal),
        ("Comprimir", L::Archive),
        ("Copiar ruta", L::Link),
        ("Compartir", L::Share2),
        ("Propiedades", L::Info),
        ("Favoritos", L::Star),
        ("Panel dividido", L::Columns2),
        ("Buscar", L::Search),
        ("Actualizar", L::RefreshCw),
        ("Etiquetas", L::Tag),
        ("Nueva pestaña", L::Plus),
        ("Ajustes", L::Settings),
    ];
    let mut entries: Vec<RadialEntry> = demo_specs
        .iter()
        .filter(|(label, _)| !is_action_hidden(label, &hidden))
        .take(cfg.max_icons)
        .map(|&(label, icon)| RadialEntry {
            label: SharedString::from(label),
            short_label: compact_label(label, 11),
            icon: RadialIcon::Lucide(icon),
            running: false,
            active_window: false,
            enabled: true,
            action: RadialAction::DemoNoop,
        })
        .collect();
    if entries.is_empty() {
        entries.push(RadialEntry {
            label: SharedString::from("Vista previa HUD"),
            short_label: SharedString::from("HUD"),
            icon: RadialIcon::Lucide(L::CircleDot),
            running: false,
            active_window: false,
            enabled: true,
            action: RadialAction::DemoNoop,
        });
    }
    let wb = window.bounds();
    let cx_pos = f32::from(wb.origin.x) + f32::from(wb.size.width) * 0.5;
    let cy_pos = f32::from(wb.origin.y) + f32::from(wb.size.height) * 0.5;
    let area = window.display(cx).map(|d| d.bounds()).unwrap_or(wb);
    let screen = ScreenRect::new(
        f32::from(area.origin.x),
        f32::from(area.origin.y),
        f32::from(area.origin.x + area.size.width),
        f32::from(area.origin.y + area.size.height),
    );
    let display = window.display(cx).map(|d| d.id());
    open_popup(
        entries,
        SharedString::from("VISTA PREVIA"),
        cx_pos,
        cy_pos,
        screen,
        display,
        false,
        Some(window.window_handle()),
        None,
        cx,
    );
}

#[allow(clippy::too_many_arguments)]
fn open_popup(
    entries: Vec<RadialEntry>,
    title: SharedString,
    cursor_x: f32,
    cursor_y: f32,
    screen: ScreenRect,
    display: Option<DisplayId>,
    compact_icons: bool,
    origin_window: Option<AnyWindowHandle>,
    fallback_list: Option<Rc<dyn Fn(&mut App)>>,
    cx: &mut App,
) -> bool {
    close(cx);
    let cfg = RadialConfig::from_settings(cx.global::<Settings>());
    let layout = RadialLayout::compute_scaled(cursor_x, cursor_y, screen, entries.len(), compact_icons, cfg.scale);
    let bounds = Bounds::new(
        point(px(layout.window_rect.left), px(layout.window_rect.top)),
        size(px(layout.window_rect.width()), px(layout.window_rect.height())),
    );
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        ..Default::default()
    };

    // Mark the radial host as opening BEFORE `open_window_sync`, so synchronous blur events on
    // the originating window (e.g. address bar / rename inputs) see `fluent_menu::is_open == true`
    // and keep their edit mode and text selection alive.
    cx.set_global(RadialHost(Some(RadialHostState::Opening { origin: origin_window })));
    if origin_window.is_some() {
        set_keep_active_look(true);
    }

    let opened = cx.open_window_sync(opts, move |window, cx| {
        #[cfg(windows)]
        {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = window.window_handle()
                && let RawWindowHandle::Win32(h) = h.as_raw()
            {
                let hwnd = h.hwnd.get();
                rf_win::window::set_dark_mode(hwnd, true);
                crate::glass::keep_out_of_capture(hwnd);
                // Run SetWindowPos(SWP_FRAMECHANGED) on the next foreground turn, strictly outside
                // `open_window_sync` / `flush_effects`, so GPUI's App RefCell is never re-entered.
                cx.spawn(async move |_| strip_square_frame(hwnd)).detach();
            }
        }
        cx.new(|cx| {
            RadialMenuView::new(
                entries,
                title,
                cursor_x,
                cursor_y,
                screen,
                compact_icons,
                cfg,
                origin_window,
                fallback_list,
                window,
                cx,
            )
        })
    });

    match opened {
        Ok(handle) => {
            cx.set_global(RadialHost(Some(RadialHostState::Open {
                popup: handle.into(),
                origin: origin_window,
            })));
            true
        }
        Err(e) => {
            cx.set_global(RadialHost(None));
            if !crate::fluent_menu::is_open(cx) {
                set_keep_active_look(false);
            }
            log::warn!("radial_menu: failed to open HUD popup: {e:#}");
            false
        }
    }
}

struct RadialMenuView {
    stack: Vec<(SharedString, Vec<RadialEntry>)>,
    entries: Vec<RadialEntry>,
    title: SharedString,
    cursor_x: f32,
    cursor_y: f32,
    screen: ScreenRect,
    compact_icons: bool,
    cfg: RadialConfig,
    layout: RadialLayout,
    hovered: HitResult,
    opened: Instant,
    closing: Option<Instant>,
    focus: FocusHandle,
    origin_window: Option<AnyWindowHandle>,
    restore_origin_on_close: Option<Vec<WindowId>>,
    fallback_list: Option<Rc<dyn Fn(&mut App)>>,
    _activation_sub: Subscription,
}

impl RadialMenuView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        entries: Vec<RadialEntry>,
        title: SharedString,
        cursor_x: f32,
        cursor_y: f32,
        screen: ScreenRect,
        compact_icons: bool,
        cfg: RadialConfig,
        origin_window: Option<AnyWindowHandle>,
        fallback_list: Option<Rc<dyn Fn(&mut App)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let layout = RadialLayout::compute_scaled(cursor_x, cursor_y, screen, entries.len(), compact_icons, cfg.scale);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let _activation_sub = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.begin_close(window, cx);
            }
        });
        Self {
            stack: Vec::new(),
            entries,
            title,
            cursor_x,
            cursor_y,
            screen,
            compact_icons,
            cfg,
            layout,
            hovered: HitResult::Core,
            opened: Instant::now(),
            closing: None,
            focus,
            origin_window,
            restore_origin_on_close: None,
            fallback_list,
            _activation_sub,
        }
    }

    fn begin_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing.is_some() {
            return;
        }
        let anim_on = crate::settings::animations() && self.cfg.anim != RadialAnim::Off;
        if !anim_on {
            let wid = window.window_handle().window_id();
            let origin = self.origin_window;
            let restore = self.restore_origin_on_close.take();
            window.remove_window();
            cx.defer(move |cx| finish_close(wid, origin, restore, cx));
            return;
        }
        self.closing = Some(Instant::now());
        self.hovered = HitResult::Outside;
        cx.notify();
    }

    fn begin_close_restoring(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.restore_origin_on_close.is_none() {
            self.restore_origin_on_close = Some(cx.windows().into_iter().map(|w| w.window_id()).collect());
        }
        self.begin_close(window, cx);
    }

    fn set_page(&mut self, title: SharedString, entries: Vec<RadialEntry>, cx: &mut Context<Self>) {
        self.title = title;
        self.entries = entries;
        self.layout = RadialLayout::compute_scaled(
            self.cursor_x,
            self.cursor_y,
            self.screen,
            self.entries.len(),
            self.compact_icons,
            self.cfg.scale,
        );
        self.hovered = HitResult::Core;
        self.opened = Instant::now();
        cx.notify();
    }

    fn activate_entry(&mut self, entry: RadialEntry, window: &mut Window, cx: &mut Context<Self>) {
        if !entry.enabled || self.closing.is_some() {
            return;
        }
        match entry.action {
            RadialAction::Nested(children) => {
                let prev = std::mem::replace(&mut self.entries, (*children).clone());
                let prev_title = std::mem::replace(&mut self.title, entry.short_label);
                self.stack.push((prev_title, prev));
                let next_entries = self.entries.clone();
                let next_title = self.title.clone();
                self.set_page(next_title, next_entries, cx);
            }
            RadialAction::FallbackList => {
                let fb = self.fallback_list.clone();
                close(cx);
                if let Some(run) = fb {
                    cx.defer(move |cx| run(cx));
                }
            }
            RadialAction::Global(run) => {
                self.begin_close(window, cx);
                cx.defer(move |cx| run(cx));
            }
            RadialAction::OnWindow(run) => {
                let origin = self.origin_window;
                self.begin_close_restoring(window, cx);
                if let Some(h) = origin {
                    cx.defer(move |cx| {
                        let _ = h.update(cx, |_, w, cx| {
                            run(w, cx);
                            w.refresh();
                        });
                    });
                }
            }
            RadialAction::DemoNoop => {
                self.begin_close_restoring(window, cx);
            }
        }
    }

    fn handle_click(&mut self, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing.is_some() {
            return;
        }
        match self.layout.hit_test(f32::from(pos.x), f32::from(pos.y)) {
            HitResult::Core => {
                if let Some((prev_title, prev_entries)) = self.stack.pop() {
                    self.set_page(prev_title, prev_entries, cx);
                } else {
                    self.begin_close_restoring(window, cx);
                }
            }
            HitResult::Outside => self.begin_close(window, cx),
            HitResult::Sector(idx) => {
                if let Some(entry) = self.entries.get(idx).cloned() {
                    self.activate_entry(entry, window, cx);
                } else {
                    self.begin_close(window, cx);
                }
            }
        }
    }
}

impl Render for RadialMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let cfg = self.cfg.clone();
        let animate = crate::settings::animations() && cfg.anim != RadialAnim::Off;
        let close_dur = (cfg.anim_ms * 0.82).max(90.0);

        let (raw_t, is_closing) = if let Some(closed_at) = self.closing {
            let elapsed = closed_at.elapsed().as_secs_f32() * 1000.0;
            if !animate || elapsed >= close_dur {
                let wid = window.window_handle().window_id();
                let origin = self.origin_window;
                let restore = self.restore_origin_on_close.take();
                cx.defer(move |cx| finish_close(wid, origin, restore, cx));
                window.remove_window();
                return div().id("jdk-radial-hud-closed").size_full();
            }
            let weak = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            });
            ((elapsed / close_dur).clamp(0.0, 1.0), true)
        } else if animate {
            let elapsed = self.opened.elapsed().as_secs_f32() * 1000.0;
            if elapsed < cfg.anim_ms + 16.0 {
                let weak = cx.entity().downgrade();
                window.on_next_frame(move |_, cx| {
                    let _ = weak.update(cx, |_, cx| cx.notify());
                });
            }
            ((elapsed / cfg.anim_ms).clamp(0.0, 1.0), false)
        } else {
            (1.0, false)
        };

        let overall_t = if is_closing { 1.0 - ease_in_cubic(raw_t) } else { ease_out_cubic(raw_t) };
        let ring_accent = cfg.ring_color.unwrap_or(p.accent);
        let bg_base = cfg.bg_color.unwrap_or_else(|| {
            if p.dark {
                hsla(ring_accent.h, 0.24, 0.09, 1.0)
            } else {
                hsla(ring_accent.h, 0.14, 0.96, 1.0)
            }
        });

        let layout = self.layout.clone();
        let hovered = if is_closing { HitResult::Outside } else { self.hovered };
        let running_flags: Vec<(bool, bool)> = self.entries.iter().map(|e| (e.running, e.active_window)).collect();
        let ring_motions: Vec<RingMotion> = (0..layout.ring_count)
            .map(|r| ring_motion(cfg.anim, r, layout.ring_count, raw_t, is_closing))
            .collect();

        let canvas_layout = layout.clone();
        let canvas_motions = ring_motions.clone();
        let canvas_cfg = cfg.clone();
        let dark_theme = p.dark;
        let hud_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                paint_hud(
                    window,
                    ox,
                    oy,
                    &canvas_layout,
                    &canvas_motions,
                    &running_flags,
                    hovered,
                    ring_accent,
                    bg_base,
                    dark_theme,
                    &canvas_cfg,
                    overall_t,
                );
            },
        )
        .size_full()
        .absolute()
        .top_0()
        .left_0();

        let (center_title, center_sub) = if cfg.show_labels {
            match hovered {
                HitResult::Sector(idx) => self
                    .entries
                    .get(idx)
                    .map(|e| {
                        let sub = if e.active_window {
                            "●"
                        } else if e.running {
                            "•"
                        } else {
                            ""
                        };
                        (compact_label(&e.label, 13), SharedString::from(sub))
                    })
                    .unwrap_or_else(|| (SharedString::from(""), SharedString::from(""))),
                _ => {
                    let hint = if !self.stack.is_empty() { "←" } else { "" };
                    (SharedString::from(hint), SharedString::from(""))
                }
            }
        } else {
            (SharedString::from(""), SharedString::from(""))
        };

        let mut root = div()
            .id("jdk-radial-hud")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                if this.closing.is_some() {
                    return;
                }
                let next = this.layout.hit_test(f32::from(ev.position.x), f32::from(ev.position.y));
                if next != this.hovered {
                    this.hovered = next;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.handle_click(ev.position, window, cx);
            }))
            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| {
                if let Some(fb) = this.fallback_list.clone() {
                    close(cx);
                    cx.defer(move |cx| fb(cx));
                } else {
                    this.begin_close(window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    this.begin_close_restoring(window, cx);
                }
            }))
            .child(hud_canvas);

        let (px_x, px_y) = layout.pivot;
        for (idx, sector) in layout.sectors.iter().enumerate() {
            let Some(entry) = self.entries.get(idx) else { continue };
            let rm = ring_motions.get(sector.ring).copied().unwrap_or(RingMotion { scale: 1.0, angle_offset: 0.0, alpha: 1.0 });
            if rm.alpha < 0.02 {
                continue;
            }
            let is_hot = hovered == HitResult::Sector(idx);
            let lift = if is_hot { HOVER_LIFT_PX } else { 0.0 };
            let angle = sector.mid_rad + rm.angle_offset;
            let (sm, cm) = angle.sin_cos();
            let base_r = (sector.icon_pos.0 - px_x).hypot(sector.icon_pos.1 - px_y);
            let icon_r = (base_r + lift) * rm.scale;
            let ix = px_x + cm * icon_r;
            let iy = px_y + sm * icon_r;

            let ring_adjust = match layout.ring_count {
                1 => 2.0,
                2 => 0.0,
                _ => -2.0,
            };
            let base_px = ((cfg.icon_size + ring_adjust) * cfg.scale.sqrt()).clamp(13.0, 34.0);
            let icon_px = if is_hot { base_px + 4.0 } else { base_px };
            let icon_color = radial_icon_color(&entry.icon, cfg.icon_style, &p, cfg.icon_color, entry.enabled, is_hot);
            let icon_el = render_radial_icon(&entry.icon, cfg.icon_style, icon_px, icon_color);

            let box_sz = icon_px + 10.0;
            let slot_div = div()
                .absolute()
                .left(px(ix - box_sz * 0.5))
                .top(px(iy - box_sz * 0.5))
                .w(px(box_sz))
                .h(px(box_sz))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(is_hot, |d| {
                    let pill_bg = if dark_theme {
                        hsla(ring_accent.h, ring_accent.s.max(0.65), 0.22, 0.78)
                    } else {
                        hsla(ring_accent.h, ring_accent.s.max(0.60), 0.90, 0.86)
                    };
                    d.bg(pill_bg).border_1().border_color(ring_accent.opacity(0.92))
                })
                .opacity(rm.alpha * if entry.enabled { 1.0 } else { 0.42 })
                .child(icon_el);

            root = root.child(slot_div);
        }

        if !center_title.is_empty() && overall_t > 0.05 {
            let pill_w = (108.0 * cfg.scale.clamp(0.85, 1.25)).round();
            let pill_h = 22.0f32;
            let pill_bg = if dark_theme { hsla(bg_base.h, 0.20, 0.08, 0.88) } else { hsla(bg_base.h, 0.12, 0.97, 0.94) };
            let pill_fg = if dark_theme { white() } else { p.text };
            root = root.child(
                div()
                    .absolute()
                    .left(px(px_x - pill_w * 0.5))
                    .top(px(px_y - pill_h * 0.5))
                    .w(px(pill_w))
                    .h(px(pill_h))
                    .px(px(6.0))
                    .rounded_full()
                    .bg(pill_bg)
                    .border_1()
                    .border_color(ring_accent.opacity(0.80))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(4.0))
                    .opacity(overall_t)
                    .when(!center_sub.is_empty(), |d| {
                        d.child(div().text_size(px(9.0)).text_color(ring_accent).child(center_sub))
                    })
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pill_fg)
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .max_w(px(pill_w - 14.0))
                            .child(center_title),
                    ),
            );
        }

        root
    }
}

// ------------------------------------------------------------------ Ring Animation Math

fn ring_motion(anim: RadialAnim, ring: usize, ring_count: usize, raw_t: f32, closing: bool) -> RingMotion {
    let raw_t = raw_t.clamp(0.0, 1.0);
    match anim {
        RadialAnim::Off => RingMotion { scale: 1.0, angle_offset: 0.0, alpha: 1.0 },
        RadialAnim::Zoom => {
            let p = if closing { 1.0 - ease_in_cubic(raw_t) } else { ease_out_cubic(raw_t) };
            RingMotion { scale: 0.70 + 0.30 * p, angle_offset: 0.0, alpha: p.clamp(0.0, 1.0) }
        }
        RadialAnim::Cascade => {
            let u = staggered_ring_u(ring, ring_count, raw_t, closing, 0.14);
            let p = if closing { 1.0 - ease_in_cubic(u) } else { ease_out_cubic(u) };
            RingMotion { scale: 0.62 + 0.38 * p, angle_offset: 0.0, alpha: p.clamp(0.0, 1.0) }
        }
        RadialAnim::RingLock => {
            let u = staggered_ring_u(ring, ring_count, raw_t, closing, 0.09);
            let p = if closing { 1.0 - ease_in_cubic(u) } else { ease_out_back_soft(u) };
            let dir = if ring % 2 == 0 { 1.0 } else { -1.0 };
            let max_rot = 0.58 + (ring as f32) * 0.14;
            let angle_offset = dir * max_rot * (1.0 - p);
            RingMotion {
                scale: (0.54 + 0.46 * p).max(0.25),
                angle_offset,
                alpha: p.clamp(0.0, 1.0),
            }
        }
    }
}

fn staggered_ring_u(ring: usize, ring_count: usize, raw_t: f32, closing: bool, step: f32) -> f32 {
    let max_idx = ring_count.saturating_sub(1);
    let order = if closing { max_idx.saturating_sub(ring) } else { ring };
    let delay = (order as f32) * step;
    let span = (1.0 - (max_idx as f32) * step).max(0.35);
    ((raw_t - delay) / span).clamp(0.0, 1.0)
}

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn ease_in_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * t
}

/// Smooth ease-out with a subtle 2.5% mechanical lock overshoot so rotating rings "snap" crisply into place.
fn ease_out_back_soft(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let c1 = 0.65f32;
    let c3 = c1 + 1.0;
    let u = t - 1.0;
    1.0 + c3 * u * u * u + c1 * u * u
}

// ------------------------------------------------------------------ Vector HUD Painter

#[allow(clippy::too_many_arguments)]
fn paint_hud(
    window: &mut Window,
    ox: f32,
    oy: f32,
    layout: &RadialLayout,
    motions: &[RingMotion],
    running_flags: &[(bool, bool)],
    hovered: HitResult,
    ring_accent: Hsla,
    bg_base: Hsla,
    dark_theme: bool,
    cfg: &RadialConfig,
    overall_t: f32,
) {
    if overall_t < 0.01 {
        return;
    }
    let center = (ox + layout.pivot.0, oy + layout.pivot.1);
    let neon = hsla(ring_accent.h, ring_accent.s.max(0.68), if dark_theme { 0.62 } else { 0.44 }, 1.0);
    let outer_motion = motions.last().copied().unwrap_or(RingMotion { scale: 1.0, angle_offset: 0.0, alpha: overall_t });

    // 1. Optional full backdrop disc / fan behind all icons.
    paint_backdrop(window, center, layout, outer_motion, bg_base, neon, cfg, overall_t);

    // 2. Ring guide hairlines / Sci-Fi rotating arcs.
    paint_ring_guides(window, center, layout, motions, neon, cfg);

    // 3. Sector highlights, Sci-Fi wedges, and running-app indicators (all moving in lockstep with each ring).
    paint_sectors(window, center, layout, motions, running_flags, hovered, bg_base, neon, cfg);

    // 4. Central reticle around cursor pivot.
    paint_core_reticle(window, center, layout, hovered == HitResult::Core, bg_base, neon, cfg, overall_t);
}

#[allow(clippy::too_many_arguments)]
fn paint_backdrop(
    window: &mut Window,
    center: (f32, f32),
    layout: &RadialLayout,
    outer_motion: RingMotion,
    bg_base: Hsla,
    neon: Hsla,
    cfg: &RadialConfig,
    overall_t: f32,
) {
    let eff_alpha = match cfg.backdrop {
        RadialBackdrop::None => return,
        RadialBackdrop::SemiTransparent | RadialBackdrop::SciFi => cfg.bg_opacity * overall_t,
        RadialBackdrop::Solid => cfg.bg_opacity.max(0.92) * overall_t,
    };
    if eff_alpha < 0.01 {
        return;
    }
    let bg_r = (layout.outer_radius + 4.0) * outer_motion.scale;
    if layout.shape.is_full_circle() {
        if let Some(disc) = fill_circle(center, bg_r, 64) {
            window.paint_path(disc, bg_base.opacity(eff_alpha));
        }
    } else if let Some(fan) = fill_arc_band(center, 0.0, bg_r, layout.arc_span.0, layout.arc_span.1, 48) {
        window.paint_path(fan, bg_base.opacity(eff_alpha));
    }
    if cfg.ring_opacity > 0.01 {
        let start = layout.arc_span.0 + if layout.shape.is_full_circle() { outer_motion.angle_offset } else { 0.0 };
        if let Some(rim) = stroke_arc(center, bg_r, start, layout.arc_span.1, 1.4, 64) {
            window.paint_path(rim, neon.opacity(0.65 * cfg.ring_opacity * overall_t));
        }
        if cfg.backdrop == RadialBackdrop::SciFi {
            paint_calibration_ticks(
                window,
                center,
                bg_r + 1.5,
                bg_r + 6.5,
                start,
                layout.arc_span.1,
                neon,
                cfg.ring_opacity * overall_t,
            );
        }
    }
}

fn paint_ring_guides(
    window: &mut Window,
    center: (f32, f32),
    layout: &RadialLayout,
    motions: &[RingMotion],
    neon: Hsla,
    cfg: &RadialConfig,
) {
    if cfg.ring_opacity <= 0.01 {
        return;
    }
    let guide_alpha = match cfg.backdrop {
        RadialBackdrop::None => 0.35 * cfg.ring_opacity,
        RadialBackdrop::SciFi => 0.45 * cfg.ring_opacity,
        _ => 0.30 * cfg.ring_opacity,
    };
    for (ring, &(inner_r, outer_r)) in layout.ring_radii.iter().enumerate() {
        let rm = motions.get(ring).copied().unwrap_or(RingMotion { scale: 1.0, angle_offset: 0.0, alpha: 1.0 });
        if rm.alpha < 0.02 {
            continue;
        }
        let r = if cfg.backdrop == RadialBackdrop::None {
            ((inner_r + outer_r) * 0.5) * rm.scale
        } else {
            outer_r * rm.scale
        };
        let rot = if layout.shape.is_full_circle() { rm.angle_offset } else { 0.0 };
        if let Some(guide) = stroke_arc(center, r, layout.arc_span.0 + rot, layout.arc_span.1, 1.0, 56) {
            window.paint_path(guide, neon.opacity(guide_alpha * rm.alpha));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_sectors(
    window: &mut Window,
    center: (f32, f32),
    layout: &RadialLayout,
    motions: &[RingMotion],
    running_flags: &[(bool, bool)],
    hovered: HitResult,
    bg_base: Hsla,
    neon: Hsla,
    cfg: &RadialConfig,
) {
    for (idx, s) in layout.sectors.iter().enumerate() {
        let rm = motions.get(s.ring).copied().unwrap_or(RingMotion { scale: 1.0, angle_offset: 0.0, alpha: 1.0 });
        if rm.alpha < 0.02 {
            continue;
        }
        let is_hot = hovered == HitResult::Sector(idx);
        let run_flag = running_flags.get(idx).copied().unwrap_or((false, false));
        paint_single_sector(window, center, s, rm, is_hot, run_flag, bg_base, neon, cfg);
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_single_sector(
    window: &mut Window,
    center: (f32, f32),
    s: &rf_core::radial::Sector,
    rm: RingMotion,
    is_hot: bool,
    (is_running, is_active_win): (bool, bool),
    bg_base: Hsla,
    neon: Hsla,
    cfg: &RadialConfig,
) {
    let sweep = (s.end_rad - s.start_rad).max(0.02);
    let start = s.start_rad + rm.angle_offset;
    let mid = s.mid_rad + rm.angle_offset;
    let r_in = s.inner_r * rm.scale;
    let r_out = (s.outer_r + if is_hot { HOVER_LIFT_PX } else { 0.0 }) * rm.scale;

    if cfg.backdrop == RadialBackdrop::SciFi {
        if let Some(fill) = fill_arc_band(center, r_in, r_out, start, sweep, 10) {
            let tint = if is_hot { neon.opacity(0.34 * rm.alpha) } else { bg_base.opacity(0.28 * cfg.bg_opacity * rm.alpha) };
            window.paint_path(fill, tint);
        }
        if cfg.ring_opacity > 0.01
            && let Some(edge) = stroke_wedge(center, r_in, r_out, start, sweep, if is_hot { 1.6 } else { 0.85 }, 10)
        {
            let edge_a = if is_hot { 0.92 } else { 0.42 * cfg.ring_opacity };
            window.paint_path(edge, neon.opacity(edge_a * rm.alpha));
        }
    } else if is_hot
        && let Some(glow_arc) = stroke_arc(center, r_out, start + 0.02, (sweep - 0.04).max(0.01), 2.2, 12)
    {
        window.paint_path(glow_arc, neon.opacity(0.92 * rm.alpha));
    }

    if is_running
        && let Some(run_arc) = stroke_arc(
            center,
            (s.outer_r - 1.5) * rm.scale,
            mid - sweep * 0.18,
            sweep * 0.36,
            if is_active_win { 2.6 } else { 1.8 },
            6,
        )
    {
        let col = if is_active_win { white() } else { neon };
        window.paint_path(run_arc, col.opacity(0.92 * rm.alpha));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_core_reticle(
    window: &mut Window,
    center: (f32, f32),
    layout: &RadialLayout,
    core_hot: bool,
    bg_base: Hsla,
    neon: Hsla,
    cfg: &RadialConfig,
    overall_t: f32,
) {
    let core_r = (layout.core_radius * 0.78) * (0.65 + 0.35 * overall_t);
    if cfg.backdrop != RadialBackdrop::None
        && let Some(core_fill) = fill_circle(center, core_r, 32)
    {
        window.paint_path(core_fill, bg_base.opacity((cfg.bg_opacity * 0.85).max(0.35) * overall_t));
    }
    if let Some(c_outer) = stroke_arc(center, core_r, 0.0, TAU, if core_hot { 1.9 } else { 1.2 }, 32) {
        let a = if core_hot { 0.92 } else { (0.55 * cfg.ring_opacity).max(0.25) };
        window.paint_path(c_outer, neon.opacity(a * overall_t));
    }
    if cfg.backdrop == RadialBackdrop::SciFi
        && let Some(c_inner) = stroke_arc(center, core_r * 0.56, 0.0, TAU, 0.9, 24)
    {
        window.paint_path(c_inner, neon.opacity(0.45 * cfg.ring_opacity * overall_t));
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_calibration_ticks(
    window: &mut Window,
    center: (f32, f32),
    r0: f32,
    r1: f32,
    start_rad: f32,
    sweep_rad: f32,
    neon: Hsla,
    alpha: f32,
) {
    let total_ticks = ((sweep_rad / TAU) * 72.0).round().max(12.0) as usize;
    for i in 0..=total_ticks {
        let a = start_rad + sweep_rad * (i as f32 / total_ticks as f32);
        let major = i % 6 == 0;
        let (s, c) = a.sin_cos();
        let len_end = if major { r1 } else { r0 + (r1 - r0) * 0.55 };
        let pts = [
            point(px(center.0 + c * r0), px(center.1 + s * r0)),
            point(px(center.0 + c * len_end), px(center.1 + s * len_end)),
        ];
        if let Some(path) = build_stroke(&pts, if major { 1.5 } else { 0.9 }, false) {
            window.paint_path(path, neon.opacity((if major { 0.72 } else { 0.34 }) * alpha));
        }
    }
}

fn fill_circle(center: (f32, f32), r: f32, steps: usize) -> Option<Path> {
    let mut pts = Vec::with_capacity(steps);
    for i in 0..steps {
        let a = TAU * (i as f32 / steps as f32);
        let (s, c) = a.sin_cos();
        pts.push(point(px(center.0 + c * r), px(center.1 + s * r)));
    }
    build_fill(&pts)
}

fn fill_arc_band(center: (f32, f32), r_in: f32, r_out: f32, start: f32, sweep: f32, steps: usize) -> Option<Path> {
    let mut pts = Vec::with_capacity((steps + 1) * 2);
    for i in 0..=steps {
        let a = start + sweep * (i as f32 / steps as f32);
        let (s, c) = a.sin_cos();
        pts.push(point(px(center.0 + c * r_out), px(center.1 + s * r_out)));
    }
    if r_in <= 0.5 {
        if sweep < TAU - 0.01 {
            pts.push(point(px(center.0), px(center.1)));
        }
    } else {
        for i in (0..=steps).rev() {
            let a = start + sweep * (i as f32 / steps as f32);
            let (s, c) = a.sin_cos();
            pts.push(point(px(center.0 + c * r_in), px(center.1 + s * r_in)));
        }
    }
    build_fill(&pts)
}

fn stroke_wedge(center: (f32, f32), r_in: f32, r_out: f32, start: f32, sweep: f32, width: f32, steps: usize) -> Option<Path> {
    let mut pts = Vec::with_capacity((steps + 1) * 2);
    for i in 0..=steps {
        let a = start + sweep * (i as f32 / steps as f32);
        let (s, c) = a.sin_cos();
        pts.push(point(px(center.0 + c * r_out), px(center.1 + s * r_out)));
    }
    for i in (0..=steps).rev() {
        let a = start + sweep * (i as f32 / steps as f32);
        let (s, c) = a.sin_cos();
        pts.push(point(px(center.0 + c * r_in), px(center.1 + s * r_in)));
    }
    build_stroke(&pts, width, true)
}

fn stroke_arc(center: (f32, f32), r: f32, start: f32, sweep: f32, width: f32, steps: usize) -> Option<Path> {
    let closed = sweep >= TAU - 0.01;
    let count = if closed { steps } else { steps + 1 };
    let mut pts = Vec::with_capacity(count);
    for i in 0..count {
        let a = start + sweep * (i as f32 / steps as f32);
        let (s, c) = a.sin_cos();
        pts.push(point(px(center.0 + c * r), px(center.1 + s * r)));
    }
    build_stroke(&pts, width, closed)
}

fn build_fill(points: &[Point<Pixels>]) -> Option<Path> {
    let mut b = PathBuilder::fill();
    b.add_polygon(points, true);
    b.build().ok()
}

fn build_stroke(points: &[Point<Pixels>], width: f32, closed: bool) -> Option<Path> {
    let mut b = PathBuilder::stroke(px(width));
    b.add_polygon(points, closed);
    b.build().ok()
}

/// Parses `#RRGGBB` or `RRGGBB` into a GPUI [`Hsla`] color.
pub fn parse_hex_hsla(raw: &str) -> Option<Hsla> {
    let hex = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if hex.len() != 6 {
        return None;
    }
    let val = u32::from_str_radix(hex, 16).ok()?;
    Some(gpui_kit::rgb(val).into())
}

/// Renders one radial icon according to the chosen [`RadialIconStyle`] (Project multicolor,
/// Windows 11 Segoe Fluent, Windows full-color shell32/imageres bitmaps, Project icon pack, or Theme mono).
fn render_radial_icon(icon: &RadialIcon, style: RadialIconStyle, icon_px: f32, color: Hsla) -> AnyElement {
    match icon {
        RadialIcon::Image(img) => gpui_kit::img(img.clone())
            .size(px(icon_px))
            .object_fit(ObjectFit::Contain)
            .into_any_element(),
        RadialIcon::Dot(c) => div().size(px(11.0)).rounded_full().bg(*c).into_any_element(),
        RadialIcon::Lucide(l) | RadialIcon::Tinted(l, _) => render_styled_lucide(*l, style, icon_px, color),
        RadialIcon::None => Icon::new(L::CircleDot).size(px(icon_px - 2.0)).text_color(color).into_any_element(),
    }
}

fn render_styled_lucide(icon: L, style: RadialIconStyle, icon_px: f32, color: Hsla) -> AnyElement {
    match style {
        RadialIconStyle::WindowsShell => {
            if let Some(img) = windows_shell_bitmap(icon) {
                return gpui_kit::img(img).size(px(icon_px)).object_fit(ObjectFit::Contain).into_any_element();
            }
            #[cfg(target_os = "windows")]
            if let Some(g) = crate::icons::windows_theme_icon_glyph(icon) {
                return crate::icons::windows_theme_glyph_colored(g, px(icon_px), color);
            }
            Icon::new(icon).size(px(icon_px)).text_color(color).into_any_element()
        }
        RadialIconStyle::WindowsFluent => {
            #[cfg(target_os = "windows")]
            if let Some(g) = crate::icons::windows_theme_icon_glyph(icon) {
                return crate::icons::windows_theme_glyph_colored(g, px(icon_px), color);
            }
            Icon::new(icon).size(px(icon_px)).text_color(color).into_any_element()
        }
        RadialIconStyle::IconPack => {
            if let Some(img) = project_pack_bitmap(icon) {
                return gpui_kit::img(img).size(px(icon_px)).object_fit(ObjectFit::Contain).into_any_element();
            }
            Icon::new(icon).size(px(icon_px)).text_color(color).into_any_element()
        }
        RadialIconStyle::ProjectColors | RadialIconStyle::ThemeMono => {
            Icon::new(icon).size(px(icon_px)).text_color(color).into_any_element()
        }
    }
}

fn windows_shell_spec(icon: L) -> Option<(&'static str, i32)> {
    Some(match icon {
        L::Folder | L::FolderPlus | L::FolderInput => ("shell32.dll", -4),
        L::FolderOpen => ("shell32.dll", -5),
        L::Trash | L::TrashOff => ("shell32.dll", -32),
        L::Search => ("shell32.dll", -23),
        L::Star => ("shell32.dll", -44),
        L::Terminal => ("cmd.exe", 0),
        L::Archive => ("zipfldr.dll", -101),
        L::Wrench | L::Settings => ("shell32.dll", -316),
        L::Info => ("shell32.dll", -278),
        L::Share2 => ("shell32.dll", -269),
        L::RefreshCw | L::RotateCw => ("shell32.dll", -239),
        L::Scissors => ("imageres.dll", -5301),
        L::Copy | L::ClipboardCopy => ("shell32.dll", -134),
        L::Clipboard | L::ClipboardPaste => ("shell32.dll", -16763),
        L::Pencil | L::PencilLine | L::TextCursorInput => ("shell32.dll", -269),
        L::Eye => ("shell32.dll", -172),
        L::Link => ("shell32.dll", -16769),
        _ => return None,
    })
}

/// Maps common context-menu actions to native Windows full-color shell DLL icons (`shell32.dll` / `imageres.dll` / `zipfldr.dll` / `cmd.exe`),
/// cached per session so zero disk/Win32 work runs on subsequent frames.
fn windows_shell_bitmap(icon: L) -> Option<Arc<RenderImage>> {
    let spec = windows_shell_spec(icon)?;
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::HashMap<(&'static str, i32), Option<Arc<RenderImage>>>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    CACHE.with(|c| {
        if let Some(hit) = c.borrow().get(&spec) {
            return hit.clone();
        }
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let dll_path = std::path::PathBuf::from(sys_root).join("System32").join(spec.0);
        let icon_spec = rf_win::pkgverbs::IconSpec { path: dll_path, index: Some(spec.1) };
        let loaded = rf_win::pkgverbs::load_icon(&icon_spec, 32)
            .and_then(|bgra| crate::image_cache::to_render_image(&bgra));
        c.borrow_mut().insert(spec, loaded.clone());
        loaded
    })
}

fn project_pack_names(icon: L) -> Option<&'static [&'static str]> {
    Some(match icon {
        L::Folder | L::FolderOpen => &["folder", "folder-open"],
        L::FolderPlus => &["folder-new", "folder"],
        L::Scissors => &["edit-cut"],
        L::Copy | L::ClipboardCopy => &["edit-copy"],
        L::Clipboard | L::ClipboardPaste => &["edit-paste"],
        L::Trash | L::TrashOff => &["edit-delete", "user-trash"],
        L::Pencil | L::PencilLine | L::TextCursorInput => &["edit-rename", "document-edit"],
        L::Search => &["edit-find", "system-search"],
        L::Settings | L::Wrench => &["preferences-system", "document-properties"],
        L::Info => &["document-properties", "dialog-information"],
        L::Terminal => &["utilities-terminal"],
        L::Archive => &["package-x-generic", "application-zip"],
        L::Star => &["emblem-favorite", "bookmark-new"],
        L::Share2 => &["document-send", "emblem-shared"],
        L::RefreshCw | L::RotateCw => &["view-refresh"],
        L::Eye => &["quickview", "view-preview"],
        _ => return None,
    })
}

/// Resolves an icon from the user's active Freedesktop icon pack (`%APPDATA%\rustyfiles\icon-themes`), cached per pack.
fn project_pack_bitmap(icon: L) -> Option<Arc<RenderImage>> {
    let pack = crate::settings::icon_theme_pack();
    if pack.is_empty() {
        return None;
    }
    let names = project_pack_names(icon)?;
    crate::icon_theme::image_for_names(&pack, names, 32)
}

/// Semantic multicolor palette matching JDK-Files' explorer category colors (`theme::kind_color`).
fn project_icon_color(icon: L, p: &Palette) -> Hsla {
    use crate::icons::Category;
    let c = match icon {
        L::Folder | L::FolderOpen | L::FolderPlus | L::FolderInput | L::FolderDown | L::FolderOutput | L::FolderTree => {
            crate::theme::kind_color(Category::Folder, p.dark)
        }
        L::Trash | L::TrashOff => p.danger,
        L::Copy | L::ClipboardCopy | L::Clipboard | L::ClipboardPaste => crate::theme::kind_color(Category::Document, p.dark),
        L::Scissors | L::Terminal => crate::theme::kind_color(Category::Code, p.dark),
        L::Pencil | L::PencilLine | L::TextCursorInput => crate::theme::kind_color(Category::Audio, p.dark),
        L::Eye => crate::theme::kind_color(Category::Image, p.dark),
        L::Archive => crate::theme::kind_color(Category::Archive, p.dark),
        L::Share2 | L::Link => crate::theme::kind_color(Category::Spreadsheet, p.dark),
        L::Star => gpui_kit::rgb(0xF59E0B).into(),
        L::Tag => crate::theme::kind_color(Category::Video, p.dark),
        L::Info | L::Wrench | L::Settings => crate::theme::kind_color(Category::Executable, p.dark),
        _ => hsla(p.accent.h, p.accent.s.max(0.62), if p.dark { p.accent.l.clamp(0.48, 0.64) } else { p.accent.l.clamp(0.32, 0.48) }, 1.0),
    };
    c
}

/// Windows 11 Explorer Fluent accent palette for context-menu icons.
fn windows_icon_color(icon: L, p: &Palette) -> Hsla {
    let hex = match icon {
        L::Folder | L::FolderOpen | L::FolderPlus | L::FolderInput | L::FolderDown | L::FolderOutput | L::FolderTree | L::Star => {
            if p.dark { 0xF0C75E } else { 0xD9A31E }
        }
        L::Trash | L::TrashOff => if p.dark { 0xFF6B6B } else { 0xC42B1C },
        L::Scissors | L::Copy | L::ClipboardCopy | L::Clipboard | L::ClipboardPaste | L::Share2 | L::Link
        | L::Pencil | L::PencilLine | L::TextCursorInput | L::Plus | L::CirclePlus | L::RefreshCw | L::RotateCw => {
            if p.dark { 0x60CDFF } else { 0x0067C0 }
        }
        L::Terminal | L::Archive => if p.dark { 0x4CC2FF } else { 0x005FB8 },
        L::Eye | L::Tag => if p.dark { 0xC29BFF } else { 0x744DA9 },
        _ => if p.dark { 0x8CE0FF } else { 0x0067C0 },
    };
    gpui_kit::rgb(hex).into()
}

/// Picks the icon color honoring user override (`custom_color`), active [`RadialIconStyle`],
/// and explorer danger tint for delete actions.
fn radial_icon_color(
    icon: &RadialIcon,
    style: RadialIconStyle,
    p: &Palette,
    custom_color: Option<Hsla>,
    enabled: bool,
    is_hot: bool,
) -> Hsla {
    let default_accent = hsla(
        p.accent.h,
        p.accent.s.max(0.62),
        if p.dark { p.accent.l.clamp(0.48, 0.64) } else { p.accent.l.clamp(0.32, 0.48) },
        1.0,
    );
    let base = match icon {
        RadialIcon::Lucide(L::Trash | L::TrashOff) | RadialIcon::Tinted(L::Trash | L::TrashOff, _) => p.danger,
        _ if custom_color.is_some() => custom_color.unwrap_or(default_accent),
        RadialIcon::Tinted(_, c) if c.s >= 0.14 || c.l <= 0.80 => *c,
        RadialIcon::Lucide(l) | RadialIcon::Tinted(l, _) => match style {
            RadialIconStyle::ProjectColors | RadialIconStyle::IconPack => project_icon_color(*l, p),
            RadialIconStyle::WindowsFluent | RadialIconStyle::WindowsShell => windows_icon_color(*l, p),
            RadialIconStyle::ThemeMono => default_accent,
        },
        _ => default_accent,
    };
    if !enabled {
        return base.opacity(0.38);
    }
    if is_hot {
        let lift_l = if p.dark { (base.l + 0.10).min(0.84) } else { (base.l - 0.08).max(0.22) };
        hsla(base.h, base.s.max(0.65), lift_l, 1.0)
    } else {
        base
    }
}

/// Strips every Win32/DWM rectangular border, drop shadow, and non-client frame from our
/// transparent HUD popup so ONLY the circular / fan vector HUD is visible on screen.
#[cfg(windows)]
fn strip_square_frame(hwnd: isize) {
    use std::mem::size_of;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{
        DWMNCRP_DISABLED, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_EXCLUDED_FROM_PEEK,
        DWMWA_NCRENDERING_POLICY, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
        DwmSetWindowAttribute,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GCL_STYLE, GWL_EXSTYLE, GWL_STYLE, GetClassLongPtrW, GetWindowLongPtrW, HWND_TOPMOST,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetClassLongPtrW,
        SetWindowLongPtrW, SetWindowPos, WS_BORDER, WS_CAPTION, WS_DLGFRAME, WS_EX_APPWINDOW,
        WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE, WS_POPUP,
        WS_SYSMENU, WS_THICKFRAME,
    };
    const CS_DROPSHADOW: usize = 0x0002_0000;
    let h = HWND(hwnd as *mut _);
    // SAFETY: Operates strictly on our own freshly created GPUI popup HWND on the UI thread.
    unsafe {
        let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let strip_s = WS_CAPTION.0 | WS_THICKFRAME.0 | WS_BORDER.0 | WS_DLGFRAME.0 | WS_SYSMENU.0;
        let new_style = (style & !strip_s) | WS_POPUP.0;
        SetWindowLongPtrW(h, GWL_STYLE, new_style as isize);

        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let strip_ex = WS_EX_APPWINDOW.0 | WS_EX_WINDOWEDGE.0 | WS_EX_CLIENTEDGE.0 | WS_EX_DLGMODALFRAME.0;
        let new_ex = (ex & !strip_ex) | WS_EX_TOOLWINDOW.0;
        SetWindowLongPtrW(h, GWL_EXSTYLE, new_ex as isize);

        let cls_style = GetClassLongPtrW(h, GCL_STYLE);
        if cls_style & CS_DROPSHADOW != 0 {
            SetClassLongPtrW(h, GCL_STYLE, (cls_style & !CS_DROPSHADOW) as isize);
        }

        let set_attr = |attr, val: u32| {
            let _ = DwmSetWindowAttribute(h, attr, &val as *const u32 as *const _, size_of::<u32>() as u32);
        };
        set_attr(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND.0 as u32);
        set_attr(DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE);
        set_attr(DWMWA_NCRENDERING_POLICY, DWMNCRP_DISABLED.0 as u32);
        set_attr(DWMWA_EXCLUDED_FROM_PEEK, 1);

        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

#[allow(dead_code)]
fn _shape_is_fan(shape: RadialShape) -> bool {
    !shape.is_full_circle()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn ring_lock_rotates_in_alternating_directions_and_reverses_on_close() {
        let open_start_r0 = ring_motion(RadialAnim::RingLock, 0, 3, 0.0, false);
        let open_start_r1 = ring_motion(RadialAnim::RingLock, 1, 3, 0.0, false);
        let open_end_r0 = ring_motion(RadialAnim::RingLock, 0, 3, 1.0, false);
        let open_end_r1 = ring_motion(RadialAnim::RingLock, 1, 3, 1.0, false);
        // Alternating rotation signs when opening, zero rotation once locked in place.
        assert!(open_start_r0.angle_offset > 0.3);
        assert!(open_start_r1.angle_offset < -0.3);
        assert!(open_end_r0.angle_offset.abs() < 1e-4 && (open_end_r0.scale - 1.0).abs() < 1e-4);
        assert!(open_end_r1.angle_offset.abs() < 1e-4 && (open_end_r1.scale - 1.0).abs() < 1e-4);

        // Closing reverses: starts locked at t=0 and rotates/retracts back to alpha=0 at t=1.
        let close_start = ring_motion(RadialAnim::RingLock, 2, 3, 0.0, true);
        let close_mid = ring_motion(RadialAnim::RingLock, 2, 3, 0.5, true);
        let close_end = ring_motion(RadialAnim::RingLock, 2, 3, 1.0, true);
        assert!(close_start.angle_offset.abs() < 1e-4 && (close_start.alpha - 1.0).abs() < 1e-4);
        assert!(close_mid.angle_offset.abs() > 0.01 && close_mid.alpha < 1.0);
        assert!(close_end.alpha <= 1e-4 && close_end.angle_offset > 0.5);
    }

    #[core::prelude::v1::test]
    fn hex_parser_and_action_filter_work_across_languages() {
        assert!(parse_hex_hsla("#38BDF8").is_some());
        assert!(parse_hex_hsla("").is_none());
        assert!(parse_hex_hsla("zzzzzz").is_none());

        let hidden = vec!["cut".to_string(), "delete".to_string(), "copy".to_string()];
        assert!(is_action_hidden("Cortar  (Ctrl+X)", &hidden));
        assert!(is_action_hidden("Sil (Del)", &hidden));
        assert!(is_action_hidden("Copiar", &hidden));
        // "Copiar ruta" must NOT be falsely hidden when only "copy" is hidden.
        assert!(!is_action_hidden("Copiar ruta", &hidden));
        assert!(!is_action_hidden("Propiedades", &hidden));
    }

    #[core::prelude::v1::test]
    fn radial_icons_respect_custom_color_and_explorer_defaults() {
        let p = Palette::dark();
        let folder_proj = radial_icon_color(&RadialIcon::Lucide(L::Folder), RadialIconStyle::ProjectColors, &p, None, true, false);
        let copy_proj = radial_icon_color(&RadialIcon::Lucide(L::Copy), RadialIconStyle::ProjectColors, &p, None, true, false);
        assert_ne!(folder_proj, copy_proj, "project multicolor gives distinct hues to folders vs copy");

        let win_copy = radial_icon_color(&RadialIcon::Lucide(L::Copy), RadialIconStyle::WindowsFluent, &p, None, true, false);
        assert!(win_copy.s >= 0.60);

        let custom = parse_hex_hsla("#38BDF8").unwrap();
        let picked = radial_icon_color(&RadialIcon::Lucide(L::Copy), RadialIconStyle::ThemeMono, &p, Some(custom), true, false);
        assert_eq!(picked, custom);

        let del = radial_icon_color(&RadialIcon::Lucide(L::Trash), RadialIconStyle::ProjectColors, &p, Some(custom), true, false);
        assert_eq!(del, p.danger);
    }
}
