//! Full customization UI for JDK-Files' Sci-Fi HUD Radial Menu inside Settings › Context Menu.
//!
//! Exposes live controls for backdrop style & opacity, bidirectional open/reverse-close animations,
//! animation speed, icon count (`6..=36`), HUD scale, icon size, ring glow opacity, independent
//! icon/ring/backdrop color palettes, content toggles, per-action visibility chips, reset, and
//! a one-click live preview button (`Probar HUD ahora`).

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::settings::{self, Settings};
use crate::settings_view::{card, dropdown, sw};
use crate::theme::{self, Palette};

#[derive(Clone, Copy, PartialEq, Eq)]
enum IconStyleChoice {
    ProjectColors,
    WindowsFluent,
    WindowsShell,
    IconPack,
    ThemeMono,
}

impl IconStyleChoice {
    fn from_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "windows" | "windows_fluent" | "fluent" => Self::WindowsFluent,
            "windows_shell" | "shell32" | "win_classic" => Self::WindowsShell,
            "icon_pack" | "pack" | "project_pack" => Self::IconPack,
            "theme" | "mono" | "accent" => Self::ThemeMono,
            _ => Self::ProjectColors,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::ProjectColors => "project_colors",
            Self::WindowsFluent => "windows",
            Self::WindowsShell => "windows_shell",
            Self::IconPack => "icon_pack",
            Self::ThemeMono => "theme",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BackdropChoice {
    SemiTransparent,
    SciFi,
    None,
    Solid,
}

impl BackdropChoice {
    fn from_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scifi" | "sci_fi" | "hud" => Self::SciFi,
            "none" | "floating" | "icons" => Self::None,
            "solid" => Self::Solid,
            _ => Self::SemiTransparent,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::SemiTransparent => "semitransparent",
            Self::SciFi => "scifi",
            Self::None => "none",
            Self::Solid => "solid",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnimChoice {
    RingLock,
    Zoom,
    Cascade,
    Off,
}

impl AnimChoice {
    fn from_str(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "zoom" => Self::Zoom,
            "cascade" => Self::Cascade,
            "off" | "none" => Self::Off,
            _ => Self::RingLock,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::RingLock => "ring_lock",
            Self::Zoom => "zoom",
            Self::Cascade => "cascade",
            Self::Off => "off",
        }
    }
}

const ACCENT_SWATCHES: &[(&str, &str, u32)] = &[
    ("Cian HUD", "#38BDF8", 0x38BDF8),
    ("Verde", "#22C55E", 0x22C55E),
    ("Azul", "#3B82F6", 0x3B82F6),
    ("Ámbar", "#F59E0B", 0xF59E0B),
    ("Rojo", "#F43F5E", 0xF43F5E),
    ("Magenta", "#EC4899", 0xEC4899),
    ("Violeta", "#A855F7", 0xA855F7),
    ("Turquesa", "#14B8A6", 0x14B8A6),
    ("Blanco", "#FFFFFF", 0xFFFFFF),
    ("Oscuro", "#111827", 0x111827),
];

const BG_SWATCHES: &[(&str, &str, u32)] = &[
    ("Azul Noche", "#1E3A5F", 0x1E3A5F),
    ("Cian Profundo", "#155E75", 0x155E75),
    ("Esmeralda", "#166534", 0x166534),
    ("Índigo", "#3730A3", 0x3730A3),
    ("Púrpura", "#6B21A8", 0x6B21A8),
    ("Vino", "#881337", 0x881337),
    ("Ámbar Oscuro", "#92400E", 0x92400E),
    ("Grafito", "#334155", 0x334155),
    ("Negro", "#090C12", 0x090C12),
    ("Hielo", "#CBD5E1", 0xCBD5E1),
    ("Blanco", "#FFFFFF", 0xFFFFFF),
];

const ACTION_CHIPS: &[(&str, &str)] = &[
    ("cut", "Cortar"),
    ("copy", "Copiar"),
    ("paste", "Pegar"),
    ("rename", "Renombrar"),
    ("delete", "Eliminar"),
    ("properties", "Propiedades"),
    ("terminal", "Terminal"),
    ("compress", "Comprimir"),
    ("share", "Compartir"),
    ("copy_path", "Copiar ruta"),
];

/// Appends all radial HUD customization cards into the Context Menu settings page.
pub(crate) fn push_cards(v: &mut Vec<AnyElement>, p: &Palette, s: &Settings) {
    let backdrop = BackdropChoice::from_str(&s.radial_backdrop);
    let anim = AnimChoice::from_str(&s.radial_anim);
    let icon_style = IconStyleChoice::from_str(&s.radial_icon_style);

    // 1. Live preview & Reset action bar.
    v.push(card(
        p,
        L::Sparkles,
        "Personalización avanzada del HUD Radial",
        Some("Prueba cualquier cambio al instante con «Probar HUD» (haz clic fuera o pulsa Escape para ver la animación inversa al cerrar)."),
        h_flex()
            .gap_2()
            .items_center()
            .child(
                h_flex()
                    .id("radial-demo-btn")
                    .h(px(30.0))
                    .px_3()
                    .gap_1p5()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.accent)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent_text)
                    .cursor_pointer()
                    .hover(|st| st.opacity(0.90))
                    .child(Icon::new(L::Sparkles).size(px(14.0)))
                    .child("Probar HUD")
                    .on_click(|_, window, cx| crate::radial_menu::open_demo_preview(window, cx)),
            )
            .child(
                h_flex()
                    .id("radial-reset-btn")
                    .h(px(30.0))
                    .px_2p5()
                    .gap_1()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.tile_bg)
                    .border_1()
                    .border_color(p.border)
                    .text_xs()
                    .text_color(p.text_secondary)
                    .cursor_pointer()
                    .hover(|st| st.bg(p.hover).text_color(p.text))
                    .child(Icon::new(L::RotateCcw).size(px(13.0)))
                    .child("Restablecer")
                    .on_click(|_, _, cx| reset_radial_defaults(cx)),
            )
            .into_any_element(),
    ));

    // 2. Backdrop style.
    v.push(card(
        p,
        L::Layers,
        "Fondo del HUD radial",
        Some("Elige entre fondo completo semi-transparente, HUD Sci-Fi con sectores y marcas, solo íconos flotantes o fondo sólido."),
        dropdown(
            "radial-backdrop-style",
            p,
            backdrop,
            vec![
                (BackdropChoice::SemiTransparent, "Fondo completo semi-transparente".into()),
                (BackdropChoice::SciFi, "HUD Sci-Fi (sectores, retícula y marcas)".into()),
                (BackdropChoice::None, "Solo íconos flotantes (sin fondo)".into()),
                (BackdropChoice::Solid, "Fondo sólido".into()),
            ],
            |s, val| s.radial_backdrop = val.as_str().into(),
        ),
    ));

    // 3. Animation style & speed.
    v.push(card(
        p,
        L::RefreshCw,
        "Animación al abrir y cerrar",
        Some("«Anillos encajando» gira los anillos en sentidos alternos hasta encajar al abrir y reproduce el efecto al revés al desaparecer."),
        dropdown(
            "radial-anim-style",
            p,
            anim,
            vec![
                (AnimChoice::RingLock, "Anillos encajando (gira y encaja / inverso al cerrar)".into()),
                (AnimChoice::Zoom, "Expansión radial suave (zoom / inverso)".into()),
                (AnimChoice::Cascade, "Cascada por anillos (centro ↔ exterior)".into()),
                (AnimChoice::Off, "Sin animación (instantáneo)".into()),
            ],
            |s, val| s.radial_anim = val.as_str().into(),
        ),
    ));

    if anim != AnimChoice::Off {
        v.push(card(
            p,
            L::Clock,
            "Velocidad de animación del HUD",
            Some("Duración de apertura y cierre inverso (100 ms = muy rápida, 440 ms = cinematográfica)."),
            stepper_u16("radial-anim-ms", p, s.radial_anim_ms, 100, 500, 20, "ms", |s, val| s.radial_anim_ms = val),
        ));
    }

    // 4. Icon count, HUD scale, Icon size.
    v.push(card(
        p,
        L::LayoutGrid,
        "Cantidad máxima de íconos",
        Some("Cuántas acciones mostrar en el HUD radial antes de agrupar en «Más…» (de 6 a 36 íconos en hasta 3 anillos)."),
        h_flex()
            .gap_2()
            .items_center()
            .child(quick_u8_chips("radial-cnt", p, s.radial_max_icons, &[8, 12, 20, 36], |s, val| s.radial_max_icons = val))
            .child(stepper_u8("radial-max-icons", p, s.radial_max_icons, 6, 36, 2, "", |s, val| s.radial_max_icons = val))
            .into_any_element(),
    ));

    v.push(card(
        p,
        L::Maximize2,
        "Tamaño general del HUD (escala)",
        Some("Ajusta el diámetro total del círculo o abanico y el espacio entre anillos."),
        stepper_u16("radial-scale", p, s.radial_scale, 65, 140, 5, "%", |s, val| s.radial_scale = val),
    ));

    v.push(card(
        p,
        L::Image,
        "Tamaño de los íconos del HUD",
        Some("Tamaño base de cada ícono dentro de los anillos (en píxeles)."),
        stepper_u8("radial-icon-size", p, s.radial_icon_size, 14, 32, 2, "px", |s, val| s.radial_icon_size = val),
    ));

    // 5. Opacities.
    if backdrop != BackdropChoice::None {
        v.push(card(
            p,
            L::Eye,
            "Opacidad del fondo del HUD",
            Some("Controla qué tan translúcido o denso se ve el fondo detrás de los íconos (0%–100%)."),
            stepper_u8("radial-bg-opacity", p, s.radial_bg_opacity, 0, 100, 10, "%", |s, val| s.radial_bg_opacity = val),
        ));
    }

    v.push(card(
        p,
        L::CircleDot,
        "Intensidad de anillos y retícula",
        Some("Visibilidad de los aros guía, separadores de sectores y retícula central (0% = ocultos)."),
        stepper_u8("radial-ring-opacity", p, s.radial_ring_opacity, 0, 100, 10, "%", |s, val| s.radial_ring_opacity = val),
    ));

    // 6. Icon style & custom color palettes.
    v.push(card(
        p,
        L::Sparkles,
        "Estilo de íconos del HUD",
        Some("Elige entre los íconos multicolor del proyecto, los íconos y colores nativos de Windows 11, los íconos 3D a color de Windows (shell32), el pack de íconos del proyecto o monocromo del tema."),
        dropdown(
            "radial-icon-style",
            p,
            icon_style,
            vec![
                (IconStyleChoice::ProjectColors, "Colores del proyecto (JDK-Files multicolor)".into()),
                (IconStyleChoice::WindowsFluent, "Íconos y colores de Windows 11 (Segoe Fluent)".into()),
                (IconStyleChoice::WindowsShell, "Íconos reales de Windows (shell32 a todo color)".into()),
                (IconStyleChoice::IconPack, "Pack de íconos activo del proyecto".into()),
                (IconStyleChoice::ThemeMono, "Monocromo del tema / color fijo".into()),
            ],
            |s, val| s.radial_icon_style = val.as_str().into(),
        ),
    ));

    v.push(card(
        p,
        L::Palette,
        "Color de los íconos del HUD",
        Some("«Auto» respeta el estilo elegido arriba (multicolor del proyecto, Windows 11 o tema). Selecciona una muestra si quieres teñir los íconos vectoriales de un solo color fijo."),
        color_swatch_row("radial-ico-col", p, &s.radial_icon_color, ACCENT_SWATCHES, |s, hex| s.radial_icon_color = hex),
    ));

    v.push(card(
        p,
        L::Sparkles,
        "Color de los anillos y brillo HUD",
        Some("Color de los aros guía, marcas de calibración y resaltado al pasar el mouse («Auto» sigue tu tema)."),
        color_swatch_row("radial-ring-col", p, &s.radial_ring_color, ACCENT_SWATCHES, |s, hex| s.radial_ring_color = hex),
    ));

    if backdrop != BackdropChoice::None {
        v.push(card(
            p,
            L::Sun,
            "Color del fondo del HUD",
            Some("Tinte base del disco o abanico semi-transparente («Auto» adapta oscuro/claro según tu tema)."),
            color_swatch_row("radial-bg-col", p, &s.radial_bg_color, BG_SWATCHES, |s, hex| s.radial_bg_color = hex),
        ));
    }

    // 7. Content toggles.
    v.push(card(
        p,
        L::Tag,
        "Mostrar etiqueta central al pasar el cursor",
        Some("Muestra el nombre de la acción activa en una píldora flotante en el centro del HUD."),
        sw("radial-show-labels", p, s.radial_show_labels, |s, val| s.radial_show_labels = val),
    ));

    v.push(card(
        p,
        L::Scissors,
        "Incluir accesos rápidos (Cortar, Copiar, Pegar, Eliminar)",
        Some("Coloca las acciones rápidas principales en el primer anillo interior."),
        sw("radial-show-quick", p, s.radial_show_quick, |s, val| s.radial_show_quick = val),
    ));

    v.push(card(
        p,
        L::FolderOpen,
        "Incluir submenús desplegables dentro del HUD",
        Some("Permite entrar en submenús como «Nuevo», «Abrir con» o «Enviar a» directamente desde el HUD radial."),
        sw("radial-show-submenus", p, s.radial_show_submenus, |s, val| s.radial_show_submenus = val),
    ));

    v.push(card(
        p,
        L::Ellipsis,
        "Mostrar botón «Más…» hacia el menú cuadrado clásico",
        Some("Añade un acceso directo en el último espacio para abrir la lista clásica completa en cualquier momento."),
        sw("radial-show-more", p, s.radial_show_more, |s, val| s.radial_show_more = val),
    ));

    // 8. Per-action visibility chips.
    v.push(action_visibility_card(p, &s.radial_hidden_icons));
}

fn reset_radial_defaults(cx: &mut App) {
    let d = Settings::default();
    settings::update(cx, move |s| {
        s.radial_max_icons = d.radial_max_icons;
        s.radial_scale = d.radial_scale;
        s.radial_icon_size = d.radial_icon_size;
        s.radial_icon_style = d.radial_icon_style.clone();
        s.radial_backdrop = d.radial_backdrop.clone();
        s.radial_bg_opacity = d.radial_bg_opacity;
        s.radial_ring_opacity = d.radial_ring_opacity;
        s.radial_icon_color = d.radial_icon_color.clone();
        s.radial_ring_color = d.radial_ring_color.clone();
        s.radial_bg_color = d.radial_bg_color.clone();
        s.radial_anim = d.radial_anim.clone();
        s.radial_anim_ms = d.radial_anim_ms;
        s.radial_show_labels = d.radial_show_labels;
        s.radial_show_quick = d.radial_show_quick;
        s.radial_show_submenus = d.radial_show_submenus;
        s.radial_show_more = d.radial_show_more;
        s.radial_hidden_icons = d.radial_hidden_icons.clone();
    });
}

#[allow(clippy::too_many_arguments)]
fn stepper_u8(
    id: &'static str,
    p: &Palette,
    val: u8,
    min: u8,
    max: u8,
    step: u8,
    unit: &'static str,
    set: fn(&mut Settings, u8),
) -> AnyElement {
    let dec = val.saturating_sub(step).max(min);
    let inc = val.saturating_add(step).min(max);
    let text = if unit.is_empty() { format!("{val}") } else { format!("{val} {unit}") };
    h_flex()
        .gap_1()
        .items_center()
        .child(step_btn((id, 0usize), "−", val > min, p, move |cx| settings::update(cx, |s| set(s, dec))))
        .child(
            div()
                .min_w(px(54.0))
                .text_center()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(text),
        )
        .child(step_btn((id, 1usize), "+", val < max, p, move |cx| settings::update(cx, |s| set(s, inc))))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn stepper_u16(
    id: &'static str,
    p: &Palette,
    val: u16,
    min: u16,
    max: u16,
    step: u16,
    unit: &'static str,
    set: fn(&mut Settings, u16),
) -> AnyElement {
    let dec = val.saturating_sub(step).max(min);
    let inc = val.saturating_add(step).min(max);
    let text = if unit.is_empty() { format!("{val}") } else { format!("{val} {unit}") };
    h_flex()
        .gap_1()
        .items_center()
        .child(step_btn((id, 0usize), "−", val > min, p, move |cx| settings::update(cx, |s| set(s, dec))))
        .child(
            div()
                .min_w(px(62.0))
                .text_center()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text)
                .child(text),
        )
        .child(step_btn((id, 1usize), "+", val < max, p, move |cx| settings::update(cx, |s| set(s, inc))))
        .into_any_element()
}

fn step_btn(
    id: (&'static str, usize),
    label: &'static str,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .size(px(26.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .bg(p.tile_bg)
        .border_1()
        .border_color(p.border)
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(if enabled { p.text } else { p.text_tertiary })
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .on_click(move |_, _, cx| on_click(cx))
        })
        .child(label)
        .into_any_element()
}

fn quick_u8_chips(
    prefix: &'static str,
    p: &Palette,
    current: u8,
    presets: &[u8],
    set: fn(&mut Settings, u8),
) -> AnyElement {
    let mut row = h_flex().gap_1().items_center();
    for (i, &v) in presets.iter().enumerate() {
        let active = current == v;
        row = row.child(
            div()
                .id((prefix, i))
                .h(px(26.0))
                .px_2()
                .flex()
                .items_center()
                .rounded(theme::RADIUS_SM)
                .border_1()
                .border_color(if active { p.accent } else { p.border })
                .bg(if active { p.selection } else { p.tile_bg })
                .text_xs()
                .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                .text_color(if active { p.accent } else { p.text_secondary })
                .cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .child(format!("{v}"))
                .on_click(move |_, _, cx| settings::update(cx, |s| set(s, v))),
        );
    }
    row.into_any_element()
}

fn color_swatch_row(
    prefix: &'static str,
    p: &Palette,
    current: &str,
    swatches: &[(&'static str, &'static str, u32)],
    set: fn(&mut Settings, String),
) -> AnyElement {
    let cur_norm = current.trim().to_ascii_uppercase();
    let is_auto = cur_norm.is_empty();
    let mut row = h_flex().gap_1p5().items_center().flex_wrap();
    row = row.child(
        div()
            .id((prefix, 999usize))
            .h(px(24.0))
            .px_2()
            .flex()
            .items_center()
            .rounded(theme::RADIUS_SM)
            .border_1()
            .border_color(if is_auto { p.accent } else { p.border })
            .bg(if is_auto { p.selection } else { p.tile_bg })
            .text_xs()
            .font_weight(if is_auto { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
            .text_color(if is_auto { p.accent } else { p.text_secondary })
            .cursor_pointer()
            .hover(|st| st.bg(p.hover))
            .child("Auto")
            .on_click(move |_, _, cx| settings::update(cx, |s| set(s, String::new()))),
    );
    for (i, &(name, hex_str, rgb_val)) in swatches.iter().enumerate() {
        let selected = cur_norm == hex_str;
        let r = ((rgb_val >> 16) & 0xFF) as f32 / 255.0;
        let g = ((rgb_val >> 8) & 0xFF) as f32 / 255.0;
        let b = (rgb_val & 0xFF) as f32 / 255.0;
        let luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        let fill: Hsla = gpui_kit::rgb(rgb_val).into();
        let check_color = if luma > 0.58 { gpui_kit::rgb(0x0F172A).into() } else { white() };
        let idle_border = if luma < 0.12 { hsla(0.0, 0.0, 1.0, 0.35) } else { p.border };
        row = row.child(
            div()
                .id((prefix, i))
                .size(px(24.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(fill)
                .border_2()
                .border_color(if selected { p.accent } else { idle_border })
                .cursor_pointer()
                .hover(|st| st.opacity(0.92))
                .when(selected, |d| d.child(Icon::new(L::Check).size(px(12.0)).text_color(check_color)))
                .tooltip(move |w, cx| gpui_kit::component::tooltip::Tooltip::new(name).build(w, cx))
                .on_click(move |_, _, cx| settings::update(cx, |s| set(s, hex_str.to_string()))),
        );
    }
    row.into_any_element()
}

fn action_visibility_card(p: &Palette, hidden: &[String]) -> AnyElement {
    let mut chips = h_flex().gap_1p5().flex_wrap();
    for (i, &(key, label)) in ACTION_CHIPS.iter().enumerate() {
        let is_hidden = hidden.iter().any(|h| h.eq_ignore_ascii_case(key));
        let active = !is_hidden;
        chips = chips.child(
            h_flex()
                .id(("radial-act-chip", i))
                .h(px(26.0))
                .px_2p5()
                .gap_1()
                .items_center()
                .rounded_full()
                .border_1()
                .border_color(if active { p.accent.opacity(0.80) } else { p.border })
                .bg(if active { p.selection } else { p.tile_bg })
                .text_xs()
                .text_color(if active { p.text } else { p.text_tertiary })
                .cursor_pointer()
                .hover(|st| st.bg(p.hover))
                .child(Icon::new(if active { L::Check } else { L::X }).size(px(11.0)).text_color(if active { p.accent } else { p.text_tertiary }))
                .child(label)
                .on_click(move |_, _, cx| {
                    settings::update(cx, |s| {
                        if let Some(pos) = s.radial_hidden_icons.iter().position(|h| h.eq_ignore_ascii_case(key)) {
                            s.radial_hidden_icons.remove(pos);
                        } else {
                            s.radial_hidden_icons.push(key.to_string());
                        }
                    });
                }),
        );
    }
    v_flex()
        .w_full()
        .p(px(14.0))
        .gap_2()
        .rounded(theme::RADIUS)
        .bg(p.card_bg)
        .border_1()
        .border_color(p.border)
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Icon::new(L::ListChecks).size(px(16.0)).text_color(p.accent))
                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child("Íconos y acciones visibles en el HUD")),
        )
        .child(
            div()
                .text_xs()
                .text_color(p.text_secondary)
                .child("Haz clic en cada acción para mostrarla u ocultarla del menú radial."),
        )
        .child(chips)
        .into_any_element()
}
