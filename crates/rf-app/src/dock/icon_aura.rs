//! Silhouette-hugging complementary-colour contrast aura around every taskbar/dock icon (`Settings::dock_icon_aura`).
//!
//! Reads the live local RGB backdrop captured behind each semi-transparent glass island (`rf_win::glass::BackdropColor`),
//! composites the dock's semi-transparent glass veil over it, and derives a soft opposite-hue, opposite-luminance aura:
//! - **Bitmap icons** (apps, places, left launchers, custom start icon, system tray, IME): dilated & blurred contour mask
//!   extracted once from the icon's real alpha channel (`rf_win::dock::icon_shadow::aura_mask`), tinted on demand in straight
//!   BGRA with quantized colour caching and automatic GPUI atlas retirement (`cx.drop_image`).
//! - **Vector SVG icons** (Search, Weather, Network, Volume, Battery, Bell, Security, Chevron): 8-direction offset silhouette
//!   halo using the exact same `Icon` glyph behind the foreground stroke.
//! - **4-square Start logo**: per-square tight SDF `BoxShadow` tracing the animated 4-tile Windows silhouette.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::{AnyElement, App, BoxShadow, Hsla, IntoElement, ParentElement, Pixels, RenderImage, Styled, div, point, px};
use rf_win::dock::icon_shadow::{self, AuraMask};
use rf_win::glass::BackdropColor;

use super::backdrop::IslandGlass;
use super::look::{self, Palette};

static ENABLED: AtomicBool = AtomicBool::new(true);

const CACHE_PRUNE_LIMIT: usize = 96;

struct CachedTint {
    rgb_q: [u8; 3],
    alpha_q: u8,
    image: Arc<RenderImage>,
    pad_x: f32,
    pad_y: f32,
}

#[derive(Default)]
struct SilhouetteCache {
    masks: HashMap<usize, (Weak<RenderImage>, AuraMask)>,
    tinted: HashMap<usize, CachedTint>,
    pending_retire: Vec<Arc<RenderImage>>,
}

impl SilhouetteCache {
    fn get_tinted(&mut self, img: &Arc<RenderImage>, color: Hsla) -> Option<(Arc<RenderImage>, f32, f32)> {
        let key = Arc::as_ptr(img) as usize;
        let same_icon = self
            .masks
            .get(&key)
            .and_then(|(w, _)| w.upgrade())
            .is_some_and(|alive| Arc::ptr_eq(&alive, img));
        if !same_icon {
            if let Some(old) = self.tinted.remove(&key) {
                self.pending_retire.push(old.image);
            }
            let mask = build_mask(img)?;
            self.masks.insert(key, (Arc::downgrade(img), mask));
            if self.masks.len() > CACHE_PRUNE_LIMIT {
                self.prune_dead();
            }
        }
        let (rgb_q, alpha_q) = quantize_color(color);
        if let Some(hit) = self.tinted.get(&key)
            && hit.rgb_q == rgb_q
            && hit.alpha_q == alpha_q
        {
            return Some((hit.image.clone(), hit.pad_x, hit.pad_y));
        }
        let (_, mask) = self.masks.get(&key)?;
        if mask.width == 0 || mask.height == 0 {
            return None;
        }
        let bgra = icon_shadow::tint_aura(mask, rgb_q, f32::from(alpha_q) / 255.0);
        let aura_img = super::icons::to_image(bgra)?;
        let (pad_x, pad_y) = (mask.pad_frac_x(), mask.pad_frac_y());
        if let Some(old) = self.tinted.insert(
            key,
            CachedTint { rgb_q, alpha_q, image: aura_img.clone(), pad_x, pad_y },
        ) {
            self.pending_retire.push(old.image);
        }
        Some((aura_img, pad_x, pad_y))
    }

    fn prune_dead(&mut self) {
        let dead: Vec<usize> = self
            .masks
            .iter()
            .filter_map(|(&k, (w, _))| (w.strong_count() == 0).then_some(k))
            .collect();
        for k in dead {
            self.masks.remove(&k);
            if let Some(old) = self.tinted.remove(&k) {
                self.pending_retire.push(old.image);
            }
        }
    }

    fn take_retired(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.pending_retire)
    }
}

thread_local! {
    static CACHE: RefCell<SilhouetteCache> = RefCell::new(SilhouetteCache::default());
}

fn build_mask(icon: &RenderImage) -> Option<AuraMask> {
    let size = icon.size(0);
    let data = icon.as_bytes(0)?.to_vec();
    let bgra = rf_win::thumbs::Bgra {
        width: size.width.0.max(0) as u32,
        height: size.height.0.max(0) as u32,
        data,
    };
    Some(icon_shadow::aura_mask(&bgra))
}

fn quantize_channel(v: f32, step: u8) -> u8 {
    let raw = (v.clamp(0.0, 1.0) * 255.0).round() as u16;
    let s = u16::from(step.max(1));
    (((raw + s / 2) / s) * s).min(255) as u8
}

fn quantize_color(color: Hsla) -> ([u8; 3], u8) {
    let rgba = color.to_rgb();
    (
        [
            quantize_channel(rgba.r, 12),
            quantize_channel(rgba.g, 12),
            quantize_channel(rgba.b, 12),
        ],
        quantize_channel(rgba.a, 8),
    )
}

/// Retires any replaced or dead silhouette aura images from GPUI's sprite atlas.
pub fn flush_retired(cx: &mut App) {
    let retired = CACHE.with(|c| c.borrow_mut().take_retired());
    if retired.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for img in retired {
            cx.drop_image(img, None);
        }
    });
}

/// Synced from `Settings::dock_icon_aura` on dock start and reload so `IslandGlass::poll_tone`
/// only triggers colour-shift redraws when the aura is enabled.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

pub fn global_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Whether the aura is enabled in the active `Settings` global (defaults to `true`).
pub fn is_enabled(cx: &App) -> bool {
    cx.try_global::<crate::settings::Settings>().map_or_else(global_enabled, |s| s.dock_icon_aura)
}

/// Snapshot of an island's current backdrop colour state for one render pass, avoiding repeated
/// `RefCell` borrows inside per-icon loops.
#[derive(Clone, Copy, Debug)]
pub struct AuraSource {
    pub enabled: bool,
    pub pal: Palette,
    pub plain: bool,
    pub opacity: Option<u8>,
    pub backdrop: Option<BackdropColor>,
}

impl AuraSource {
    /// Captures the island's aura inputs once per frame and flushes any retired aura textures.
    pub fn of(glass: &RefCell<IslandGlass>, pal: Palette, cx: &mut App) -> Self {
        flush_retired(cx);
        let enabled = is_enabled(cx);
        let (plain, backdrop) = if enabled {
            let g = glass.borrow();
            (g.plain() || g.fallback(), g.backdrop_color())
        } else {
            (false, None)
        };
        Self {
            enabled,
            pal,
            plain,
            opacity: look::opacity(),
            backdrop,
        }
    }

    /// Computes the opposite-colour aura `Hsla` for an icon at normalised position `t` (`0.0..=1.0`)
    /// along the island's major axis. Returns `None` when the aura switch is off.
    pub fn color_at(&self, t: f32) -> Option<Hsla> {
        if !self.enabled {
            return None;
        }
        let raw = self.backdrop.map(|b| b.sample_at(t));
        Some(compute_aura(raw, self.pal, self.plain, self.opacity))
    }
}

/// Computes the opposite-colour aura `Hsla` given an optional live backdrop sample behind the glass,
/// the island's current palette (`mix`: `0.0` dark → `1.0` light), whether the bar is solid/fallback,
/// and the optional opacity override (`0..=100`).
pub fn compute_aura(raw_bg: Option<[f32; 3]>, pal: Palette, plain: bool, opacity: Option<u8>) -> Hsla {
    let fallback_rgb = unpack_rgb(pal.fallback_fill().rgb);
    let (vis, raw) = effective_backdrop(raw_bg, fallback_rgb, pal.mix, plain, opacity);
    opposite_aura(vis, raw, pal.mix)
}

/// Composites the dock's semi-transparent glass veil over `raw_bg` using the same tint curve as
/// `rf_glass::engine::apply_tint_opacity_override`, returning `(visible_rgb, underlying_rgb)`.
pub fn effective_backdrop(
    raw_bg: Option<[f32; 3]>,
    fallback_rgb: [f32; 3],
    pal_mix: f32,
    plain: bool,
    opacity: Option<u8>,
) -> ([f32; 3], [f32; 3]) {
    let Some(bg) = raw_bg.filter(|_| !plain) else {
        return (fallback_rgb, fallback_rgb);
    };
    let op = f32::from(opacity.unwrap_or(50).min(100)) / 100.0;
    let (alpha_d, lum_d) = if op <= 0.5 {
        (op * 0.20, 1.0 - op * 0.40)
    } else {
        (0.10 + (op - 0.5) * 0.90, 0.80 - (op - 0.5) * 0.50)
    };
    let alpha_l = if op <= 0.5 { op * 1.40 } else { (0.70 + (op - 0.5) * 0.44).min(1.0) };
    let tint_d = [0.06f32, 0.06, 0.08];
    let tint_l = [0.96f32, 0.96, 0.97];
    let m = pal_mix.clamp(0.0, 1.0);
    let mut vis = [0.0f32; 3];
    for c in 0..3 {
        let dark_c = bg[c] * lum_d * (1.0 - alpha_d) + tint_d[c] * alpha_d;
        let light_c = bg[c] * (1.0 - alpha_l) + tint_l[c] * alpha_l;
        vis[c] = (dark_c + (light_c - dark_c) * m).clamp(0.0, 1.0);
    }
    (vis, bg)
}

/// Derives a high-contrast complementary-hue aura `Hsla` from the visible composited backdrop `vis`
/// and underlying `raw` colour. Guarantees strong luminance separation even on neutral mid-grey.
pub fn opposite_aura(vis: [f32; 3], raw: [f32; 3], pal_mix: f32) -> Hsla {
    let y = (0.2126 * vis[0] + 0.7152 * vis[1] + 0.0722 * vis[2]).clamp(0.0, 1.0);
    let (h_vis, s_vis, _) = rgb_to_hsl(vis);
    let (h_raw, s_raw, _) = rgb_to_hsl(raw);

    // Preserve chromatic hue cue from the live wallpaper/window behind semi-transparent glass.
    let (hue, sat_src) = if s_vis >= 0.09 {
        (h_vis, s_vis.max(s_raw * 0.72))
    } else if s_raw >= 0.14 {
        (h_raw, s_raw * 0.65)
    } else {
        (h_vis, s_vis)
    };

    let h_opp = (hue + 0.5).fract();
    // Anti-mid-grey polarity lock using the island's hysteretic `pal_mix` inside [0.44, 0.56].
    let light_aura = if y < 0.44 {
        true
    } else if y > 0.56 {
        false
    } else {
        pal_mix < 0.5
    };
    let l_opp = if light_aura {
        (0.95 - y * 0.34).clamp(0.76, 0.95)
    } else {
        (0.08 + (1.0 - y) * 0.26).clamp(0.08, 0.24)
    };
    // Keep neutral backdrops cleanly achromatic (crisp white/charcoal); tint chromatic backdrops with complementary hue.
    let s_opp = ((sat_src - 0.10) / 0.65).clamp(0.0, 1.0) * 0.80;
    let alpha = if light_aura { 0.76 } else { 0.82 };
    gpui_kit::hsla(h_opp, s_opp, l_opp, alpha)
}

/// Returns `true` when two optional backdrop colour snapshots differ enough to warrant a dock redraw.
pub fn backdrop_changed(prev: Option<BackdropColor>, next: Option<BackdropColor>) -> bool {
    const THRESHOLD: f32 = 0.035;
    match (prev, next) {
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
        (Some(a), Some(b)) => {
            if a.vertical != b.vertical || rgb_delta(a.mean, b.mean) > THRESHOLD {
                return true;
            }
            a.buckets.iter().zip(&b.buckets).any(|(&x, &y)| rgb_delta(x, y) > THRESHOLD)
        }
    }
}

fn rgb_delta(a: [f32; 3], b: [f32; 3]) -> f32 {
    (a[0] - b[0]).abs().max((a[1] - b[1]).abs()).max((a[2] - b[2]).abs())
}

fn unpack_rgb(rgb: u32) -> [f32; 3] {
    [
        ((rgb >> 16) & 0xFF) as f32 / 255.0,
        ((rgb >> 8) & 0xFF) as f32 / 255.0,
        (rgb & 0xFF) as f32 / 255.0,
    ]
}

fn rgb_to_hsl(rgb: [f32; 3]) -> (f32, f32, f32) {
    let (r, g, b) = (rgb[0].clamp(0.0, 1.0), rgb[1].clamp(0.0, 1.0), rgb[2].clamp(0.0, 1.0));
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-5 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let mut h = if (max - r).abs() < 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), l)
}

pub fn silhouette_layer(img: &Arc<RenderImage>, color: Hsla, icon_w: f32, icon_h: f32) -> Option<gpui_kit::Img> {
    let (aura_img, pad_x, pad_y) = CACHE.with(|c| c.borrow_mut().get_tinted(img, color))?;
    let dx = icon_w * pad_x;
    let dy = icon_h * pad_y;
    Some(
        gpui_kit::img(aura_img)
            .absolute()
            .left(px(-dx))
            .top(px(-dy))
            .w(px(icon_w + 2.0 * dx))
            .h(px(icon_h + 2.0 * dy)),
    )
}

/// Wraps a `size_full()` bitmap icon element (`icon_w` × `icon_h` logical px) with a precomputed
/// silhouette-hugging contour aura layer, avoiding any `Arc` clone inside hot render loops.
pub fn wrap_with_layer_full(content: AnyElement, layer: Option<gpui_kit::Img>) -> AnyElement {
    let Some(layer) = layer else {
        return content;
    };
    div().relative().size_full().child(layer).child(content).into_any_element()
}

/// Wraps a `size(side)` bitmap icon element with a precomputed silhouette-hugging contour aura layer.
pub fn wrap_with_layer_sized(content: AnyElement, side: Pixels, layer: Option<gpui_kit::Img>) -> AnyElement {
    let Some(layer) = layer else {
        return content;
    };
    div()
        .relative()
        .size(side)
        .flex()
        .items_center()
        .justify_center()
        .child(layer)
        .child(content)
        .into_any_element()
}

/// Wraps a `size(side)` bitmap icon element (`side_f` logical px) with a silhouette-hugging
/// contour aura derived from `source_img`'s real alpha shape.
pub fn wrap_bitmap_sized(
    content: AnyElement,
    source_img: &Arc<RenderImage>,
    side: Pixels,
    side_f: f32,
    aura: Option<Hsla>,
) -> AnyElement {
    let layer = aura.and_then(|c| silhouette_layer(source_img, c, side_f, side_f));
    wrap_with_layer_sized(content, side, layer)
}

/// Renders a vector SVG `Icon` with an 8-direction silhouette-conforming contour aura behind it,
/// tracing the exact strokes of the icon (bell, speaker, Wi-Fi arcs, battery, search lens, weather).
pub fn vector_icon(icon: IconName, size_px: f32, fg: Hsla, aura: Option<Hsla>) -> AnyElement {
    let side = px(size_px);
    let main = Icon::new(icon).size(side).flex_shrink_0().text_color(fg);
    let Some(color) = aura else {
        return main.into_any_element();
    };
    let r1 = (size_px * 0.075).clamp(1.0, 1.8);
    let r2 = (size_px * 0.125).clamp(1.6, 2.8) * 0.707;
    let mut inner = color;
    inner.a = (color.a * 0.56).clamp(0.0, 1.0);
    let mut outer = color;
    outer.a = (color.a * 0.30).clamp(0.0, 1.0);
    let ring: [(f32, f32, Hsla); 8] = [
        (r1, 0.0, inner),
        (-r1, 0.0, inner),
        (0.0, r1, inner),
        (0.0, -r1, inner),
        (r2, r2, outer),
        (-r2, r2, outer),
        (r2, -r2, outer),
        (-r2, -r2, outer),
    ];
    let mut box_el = div().relative().flex_shrink_0().size(side);
    for (ox, oy, c) in ring {
        box_el = box_el.child(
            div()
                .absolute()
                .left(px(ox))
                .top(px(oy))
                .size(side)
                .child(Icon::new(icon).size(side).text_color(c)),
        );
    }
    box_el.child(div().absolute().top_0().left_0().size(side).child(main)).into_any_element()
}

/// Tight contour `BoxShadow` pair for the 4 individual squares of the vector Start button logo so
/// the aura follows the exact 4-tile Windows silhouette (including hover/press/burst animation).
pub fn start_square_shadows(color: Hsla, k: f32) -> Vec<BoxShadow> {
    let mut inner = color;
    inner.a = (color.a * 0.74).clamp(0.0, 1.0);
    let mut outer = color;
    outer.a = (color.a * 0.42).clamp(0.0, 1.0);
    vec![
        BoxShadow {
            color: inner,
            offset: point(px(0.0), px(0.0)),
            blur_radius: px((2.2 * k).max(1.5)),
            spread_radius: px((0.4 * k).max(0.3)),
            inset: false,
        },
        BoxShadow {
            color: outer,
            offset: point(px(0.0), px(0.0)),
            blur_radius: px((5.0 * k).max(3.0)),
            spread_radius: px((0.9 * k).max(0.5)),
            inset: false,
        },
    ]
}

/// Renders a stacked Wi-Fi glyph (faint full arcs + active signal bars) with an exact silhouette aura.
pub fn vector_wifi(active: IconName, size_px: f32, fg: Hsla, aura: Option<Hsla>) -> AnyElement {
    let side = px(size_px);
    let faint = fg.opacity(0.3);
    let base = vector_icon(IconName::Wifi, size_px, faint, aura);
    div()
        .relative()
        .flex_shrink_0()
        .size(side)
        .child(base)
        .child(div().absolute().top_0().left_0().size(side).child(Icon::new(active).size(side).text_color(fg)))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_dark_gets_bright_white_aura_and_neutral_light_gets_dark_aura() {
        let on_dark = opposite_aura([0.08, 0.08, 0.09], [0.08, 0.08, 0.09], 0.0);
        assert!(on_dark.l >= 0.85, "expected bright aura on dark bg, got {on_dark:?}");
        assert!(on_dark.s < 0.05, "neutral dark stays achromatic: {on_dark:?}");

        let on_light = opposite_aura([0.94, 0.94, 0.95], [0.94, 0.94, 0.95], 1.0);
        assert!(on_light.l <= 0.16, "expected dark aura on light bg, got {on_light:?}");
        assert!(on_light.s < 0.05, "neutral light stays achromatic: {on_light:?}");
    }

    #[test]
    fn mid_grey_never_produces_low_contrast_grey_aura() {
        let mid = [0.50, 0.50, 0.50];
        let on_dark_glass = opposite_aura(mid, mid, 0.0);
        assert!(on_dark_glass.l >= 0.75, "dark-glass mid-grey pushes light: {on_dark_glass:?}");
        let on_light_glass = opposite_aura(mid, mid, 1.0);
        assert!(on_light_glass.l <= 0.25, "light-glass mid-grey pushes dark: {on_light_glass:?}");
    }

    #[test]
    fn chromatic_backdrops_produce_complementary_opposite_hues() {
        let blue = [0.05, 0.20, 0.85];
        let aura_blue = opposite_aura(blue, blue, 0.0);
        assert!(aura_blue.s > 0.45, "blue bg produces saturated complementary aura: {aura_blue:?}");
        assert!((aura_blue.h - 0.14).abs() < 0.08, "blue -> warm yellow/amber hue: {aura_blue:?}");
        assert!(aura_blue.l >= 0.76, "dark blue -> bright warm aura: {aura_blue:?}");

        let green = [0.10, 0.85, 0.20];
        let aura_green = opposite_aura(green, green, 1.0);
        assert!(aura_green.s > 0.45, "green bg produces saturated complementary aura: {aura_green:?}");
        assert!((aura_green.h - 0.85).abs() < 0.08, "green -> magenta/violet hue: {aura_green:?}");
        assert!(aura_green.l <= 0.24, "bright green -> deep magenta aura: {aura_green:?}");

        let red = [0.90, 0.12, 0.12];
        let aura_red = opposite_aura(red, red, 0.0);
        assert!(aura_red.s > 0.45);
        assert!((aura_red.h - 0.50).abs() < 0.05, "red -> cyan hue: {aura_red:?}");
    }

    #[test]
    fn semi_transparent_glass_compositing_retains_wallpaper_hue() {
        let raw_blue = [0.05, 0.25, 0.90];
        let aura = compute_aura(Some(raw_blue), Palette { mix: 0.0 }, false, Some(85));
        assert!(aura.s > 0.30, "semi-transparent dark glass at 85% still picks opposite hue: {aura:?}");
        assert!((aura.h - 0.13).abs() < 0.10, "opposite warm hue preserved: {aura:?}");
        assert!(aura.l >= 0.80, "bright aura over dark glass: {aura:?}");
    }

    #[test]
    fn backdrop_change_detector_ignores_tiny_jitter_and_catches_color_shift() {
        let base = BackdropColor { mean: [0.2, 0.2, 0.8], buckets: [[0.2, 0.2, 0.8]; 16], vertical: false };
        let tiny = BackdropColor { mean: [0.21, 0.2, 0.79], buckets: [[0.21, 0.2, 0.79]; 16], vertical: false };
        assert!(!backdrop_changed(Some(base), Some(tiny)));
        let shifted = BackdropColor { mean: [0.8, 0.2, 0.2], buckets: [[0.8, 0.2, 0.2]; 16], vertical: false };
        assert!(backdrop_changed(Some(base), Some(shifted)));
        assert!(backdrop_changed(None, Some(base)));
    }
}
