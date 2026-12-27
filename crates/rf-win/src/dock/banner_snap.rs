//! Pure geometry and magnetic edge-snapping for Rustyfiles' floating notification banner.
//!
//! The user can hold `Alt` + left-click anywhere on a notification banner to drag it freely across
//! the screen. On release (or while dragging), [`snap_to_edge`] magnetically snaps the banner to
//! the nearest edge of the monitor's work area (`Left`, `Right`, `Top`, `Bottom`), preserving its
//! position along that edge (and magnetically snapping to the start corner, exact centre, or end
//! corner when released within [`CORNER_MAGNET_PX`] logical pixels).

use super::layout::{Rect, px};

/// Margin between the monitor work area edge and the snapped banner, in logical pixels.
pub const EDGE_MARGIN: f32 = 14.0;
/// Logical gap between stacked / perimeter-arranged banners.
pub const STACK_GAP: f32 = 10.0;
/// Maximum simultaneous visible notification banners so a burst never floods the screen.
pub const MAX_VISIBLE_BANNERS: usize = 5;
/// Maximum fraction of monitor work-area covered by simultaneous banners (beyond the first banner).
const MAX_SCREEN_COVERAGE: f32 = 0.24;
/// Logical-pixel threshold within which a banner snaps cleanly to a corner (`0` / `1000`) or edge centre (`500`).
pub const CORNER_MAGNET_PX: f32 = 44.0;

/// Which edge of the monitor's work area the banner magnetically attaches to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BannerEdge {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

impl BannerEdge {
    pub fn code(self) -> &'static str {
        match self {
            BannerEdge::Left => "left",
            BannerEdge::Right => "right",
            BannerEdge::Top => "top",
            BannerEdge::Bottom => "bottom",
        }
    }

    pub fn from_code(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "left" => BannerEdge::Left,
            "top" => BannerEdge::Top,
            "bottom" => BannerEdge::Bottom,
            _ => BannerEdge::Right,
        }
    }
}

/// Persistent magnetic anchor of the notification banner.
///
/// `pos_milli` is the normalised position along the chosen edge in `0..=1000`:
/// - On `Left` / `Right`: `0` = top corner, `500` = vertically centred, `1000` = bottom corner.
/// - On `Top` / `Bottom`: `0` = left corner, `500` = horizontally centred, `1000` = right corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BannerAnchor {
    pub edge: BannerEdge,
    pub pos_milli: u16,
}

impl Default for BannerAnchor {
    /// Bottom-right corner of the work area (matching Windows' familiar starting corner).
    fn default() -> Self {
        Self { edge: BannerEdge::Right, pos_milli: 1000 }
    }
}

impl BannerAnchor {
    pub fn new(edge: BannerEdge, pos_milli: u16) -> Self {
        Self { edge, pos_milli: pos_milli.min(1000) }
    }
}

/// Computes the screen-space device-pixel rectangle for a banner of `size_logical` logical px
/// attached to `anchor` inside `work`.
pub fn place_banner(anchor: BannerAnchor, size_logical: (f32, f32), scale: f32, work: Rect) -> Rect {
    let margin = px(EDGE_MARGIN, scale).max(0);
    let max_w = (work.width() - margin * 2).max(1);
    let max_h = (work.height() - margin * 2).max(1);
    let w = px(size_logical.0, scale).clamp(1, max_w);
    let h = px(size_logical.1, scale).clamp(1, max_h);

    let min_x = work.left + margin;
    let max_x = (work.right - margin - w).max(min_x);
    let min_y = work.top + margin;
    let max_y = (work.bottom - margin - h).max(min_y);
    let t = f32::from(anchor.pos_milli.min(1000)) / 1000.0;

    let (x, y) = match anchor.edge {
        BannerEdge::Left => (min_x, lerp_i32(min_y, max_y, t)),
        BannerEdge::Right => (max_x, lerp_i32(min_y, max_y, t)),
        BannerEdge::Top => (lerp_i32(min_x, max_x, t), min_y),
        BannerEdge::Bottom => (lerp_i32(min_x, max_x, t), max_y),
    };
    Rect::from_xywh(x, y, w, h)
}

/// Magnetically snaps a freely dragged banner rectangle `current` to the nearest edge of `work`,
/// returning both the persisted [`BannerAnchor`] and the exact snapped device-pixel [`Rect`].
pub fn snap_to_edge(current: Rect, work: Rect, scale: f32) -> (BannerAnchor, Rect) {
    let margin = px(EDGE_MARGIN, scale).max(0);
    let w = current.width().max(1).min((work.width() - margin * 2).max(1));
    let h = current.height().max(1).min((work.height() - margin * 2).max(1));

    let min_x = work.left + margin;
    let max_x = (work.right - margin - w).max(min_x);
    let min_y = work.top + margin;
    let max_y = (work.bottom - margin - h).max(min_y);

    // Distance from each side of the dragged banner to the corresponding edge of the work area.
    let d_left = (current.left - min_x).abs();
    let d_right = (max_x - current.left).abs();
    let d_top = (current.top - min_y).abs();
    let d_bottom = (max_y - current.top).abs();

    let edge = [
        (d_right, BannerEdge::Right),
        (d_left, BannerEdge::Left),
        (d_top, BannerEdge::Top),
        (d_bottom, BannerEdge::Bottom),
    ]
    .into_iter()
    .min_by_key(|(d, _)| *d)
    .map_or(BannerEdge::Right, |(_, e)| e);

    let magnet = px(CORNER_MAGNET_PX, scale).max(0);
    let pos_milli = match edge {
        BannerEdge::Left | BannerEdge::Right => axis_milli(current.top, min_y, max_y, magnet),
        BannerEdge::Top | BannerEdge::Bottom => axis_milli(current.left, min_x, max_x, magnet),
    };

    let anchor = BannerAnchor::new(edge, pos_milli);
    let t = f32::from(anchor.pos_milli) / 1000.0;
    let (x, y) = match anchor.edge {
        BannerEdge::Left => (min_x, lerp_i32(min_y, max_y, t)),
        BannerEdge::Right => (max_x, lerp_i32(min_y, max_y, t)),
        BannerEdge::Top => (lerp_i32(min_x, max_x, t), min_y),
        BannerEdge::Bottom => (lerp_i32(min_x, max_x, t), max_y),
    };
    (anchor, Rect::from_xywh(x, y, w, h))
}

/// Clamps a freely dragged banner to remain visible inside the work area (with a small edge cushion).
pub fn clamp_drag(left: i32, top: i32, width: i32, height: i32, work: Rect) -> Rect {
    let w = width.max(1).min(work.width().max(1));
    let h = height.max(1).min(work.height().max(1));
    let x = left.clamp(work.left, (work.right - w).max(work.left));
    let y = top.clamp(work.top, (work.bottom - h).max(work.top));
    Rect::from_xywh(x, y, w, h)
}

/// Places a stack of simultaneous notification banners without overlap along the monitor perimeter:
/// - Anchored on `Left` or `Right`: stacks each new banner immediately **below** the previous one;
///   if the bottom edge is reached, extends upward along the same side, then wraps cleanly along
///   the adjacent perimeter edge.
/// - Anchored on `Top` or `Bottom`: arranges banners along the horizontal edge first and wraps
///   around the corners down/up the side edges so the center of the screen stays unobstructed.
///
/// Enforces [`MAX_VISIBLE_BANNERS`] and a gentle screen-coverage ceiling (`24%` of work area) so
/// notification bursts never cover the desktop; returns rectangles for the prefix that fits cleanly.
pub fn place_banner_stack(anchor: BannerAnchor, sizes_logical: &[(f32, f32)], scale: f32, work: Rect) -> Vec<Rect> {
    if sizes_logical.is_empty() {
        return Vec::new();
    }
    let margin = px(EDGE_MARGIN, scale).max(0);
    let gap = px(STACK_GAP, scale).max(4);
    let work_area = (work.width().max(1) as f64) * (work.height().max(1) as f64);
    let max_area = work_area * f64::from(MAX_SCREEN_COVERAGE);

    let first = place_banner(anchor, sizes_logical[0], scale, work);
    let mut placed = vec![first];
    let mut used_area = rect_area(first);

    for &sz in sizes_logical.iter().skip(1).take(MAX_VISIBLE_BANNERS.saturating_sub(1)) {
        let max_w = (work.width() - margin * 2).max(1);
        let max_h = (work.height() - margin * 2).max(1);
        let w = px(sz.0, scale).clamp(1, max_w);
        let h = px(sz.1, scale).clamp(1, max_h);
        let next_area = (w as f64) * (h as f64);
        if used_area + next_area > max_area {
            break;
        }
        let Some(rect) = next_perimeter_slot(anchor, (w, h), &placed, work, margin, gap) else {
            break;
        };
        placed.push(rect);
        used_area += next_area;
    }
    placed
}

fn rect_area(r: Rect) -> f64 {
    (r.width().max(0) as f64) * (r.height().max(0) as f64)
}

fn fits_cleanly(cand: Rect, placed: &[Rect], work: Rect, margin: i32, gap: i32) -> bool {
    if cand.left < work.left + margin
        || cand.right > work.right - margin
        || cand.top < work.top + margin
        || cand.bottom > work.bottom - margin
    {
        return false;
    }
    let pad = (gap / 2).max(1);
    !placed.iter().any(|p| {
        cand.left < p.right + pad
            && cand.right + pad > p.left
            && cand.top < p.bottom + pad
            && cand.bottom + pad > p.top
    })
}

fn next_perimeter_slot(
    anchor: BannerAnchor,
    (w, h): (i32, i32),
    placed: &[Rect],
    work: Rect,
    margin: i32,
    gap: i32,
) -> Option<Rect> {
    let min_x = work.left + margin;
    let max_x = (work.right - margin - w).max(min_x);
    let min_y = work.top + margin;
    let max_y = (work.bottom - margin - h).max(min_y);
    let first = placed[0];

    let candidates = match anchor.edge {
        BannerEdge::Left | BannerEdge::Right => side_candidates(anchor.edge, (w, h), first, placed, (min_x, max_x, min_y, max_y), gap),
        BannerEdge::Top | BannerEdge::Bottom => horiz_candidates(anchor, (w, h), first, placed, (min_x, max_x, min_y, max_y), gap),
    };
    candidates.into_iter().find(|&c| fits_cleanly(c, placed, work, margin, gap))
}

/// Candidate positions when anchored on `Left` or `Right`:
/// 1) Directly below the lowest banner on the anchored side.
/// 2) Above the highest banner on the anchored side (if bottom is full).
/// 3) Wrapping along the bottom/top perimeter, then the opposite side.
fn side_candidates(
    edge: BannerEdge,
    (w, h): (i32, i32),
    first: Rect,
    placed: &[Rect],
    (min_x, max_x, min_y, max_y): (i32, i32, i32, i32),
    gap: i32,
) -> Vec<Rect> {
    let side_x = if edge == BannerEdge::Left { min_x } else { max_x };
    let opp_x = if edge == BannerEdge::Left { max_x } else { min_x };
    let on_side = |r: &Rect| (r.left - side_x).abs() <= 100 || (r.right - (side_x + w)).abs() <= 100;
    let lowest_y = placed.iter().filter(|r| on_side(r)).map(|r| r.bottom).max().unwrap_or(first.bottom);
    let highest_y = placed.iter().filter(|r| on_side(r)).map(|r| r.top).min().unwrap_or(first.top);

    let mut out = vec![
        // 1. Immediately below the previous banner on the same side.
        Rect::from_xywh(side_x, lowest_y + gap, w, h),
        // 2. Above the stack on the same side if bottom edge was reached.
        Rect::from_xywh(side_x, highest_y - gap - h, w, h),
    ];
    // 3. Wrap around bottom/top perimeter inward from the anchored side.
    let step_x = w + gap;
    for k in 1..=3 {
        let bx = if edge == BannerEdge::Left { min_x + k * step_x } else { max_x - k * step_x };
        out.push(Rect::from_xywh(bx, max_y, w, h));
        out.push(Rect::from_xywh(bx, min_y, w, h));
    }
    // 4. Opposite side top-down as final perimeter fallback.
    out.push(Rect::from_xywh(opp_x, first.top.clamp(min_y, max_y), w, h));
    out.push(Rect::from_xywh(opp_x, min_y, w, h));
    out.push(Rect::from_xywh(opp_x, max_y, w, h));
    out
}

/// Candidate positions when anchored on `Top` or `Bottom`:
/// Spreads along the horizontal edge first, then wraps cleanly around the corners down/up the
/// side edges so notifications hug the monitor frame without encroaching on the centre.
fn horiz_candidates(
    anchor: BannerAnchor,
    (w, h): (i32, i32),
    first: Rect,
    placed: &[Rect],
    (min_x, max_x, min_y, max_y): (i32, i32, i32, i32),
    gap: i32,
) -> Vec<Rect> {
    let row_y = if anchor.edge == BannerEdge::Top { min_y } else { max_y };
    let on_row = |r: &Rect| (r.top - row_y).abs() <= 40;
    let rightmost = placed.iter().filter(|r| on_row(r)).map(|r| r.right).max().unwrap_or(first.right);
    let leftmost = placed.iter().filter(|r| on_row(r)).map(|r| r.left).min().unwrap_or(first.left);

    let prefer_right = anchor.pos_milli <= 500;
    let mut out = Vec::with_capacity(14);
    if prefer_right {
        out.push(Rect::from_xywh(rightmost + gap, row_y, w, h));
        out.push(Rect::from_xywh(leftmost - gap - w, row_y, w, h));
    } else {
        out.push(Rect::from_xywh(leftmost - gap - w, row_y, w, h));
        out.push(Rect::from_xywh(rightmost + gap, row_y, w, h));
    }

    // Wrap around the side edges from the anchored top/bottom edge (hugs the screen perimeter).
    let (near_x, far_x) = if anchor.pos_milli >= 500 { (max_x, min_x) } else { (min_x, max_x) };
    let side_step = h + gap;
    let start_y = if anchor.edge == BannerEdge::Top {
        first.bottom + gap
    } else {
        first.top - gap - h
    };
    for &sx in &[near_x, far_x] {
        for k in 0..=3 {
            let y = if anchor.edge == BannerEdge::Top {
                start_y + k * side_step
            } else {
                start_y - k * side_step
            };
            out.push(Rect::from_xywh(sx, y, w, h));
        }
    }
    out
}

fn lerp_i32(a: i32, b: i32, t: f32) -> i32 {
    a + ((b - a) as f32 * t).round() as i32
}

fn axis_milli(val: i32, min: i32, max: i32, magnet: i32) -> u16 {
    let span = max - min;
    if span <= 0 {
        return 0;
    }
    let clamped = val.clamp(min, max);
    if clamped - min <= magnet {
        return 0;
    }
    if max - clamped <= magnet {
        return 1000;
    }
    let mid = min + span / 2;
    if (clamped - mid).abs() <= magnet {
        return 500;
    }
    (((clamped - min) as f32 / span as f32) * 1000.0).round().clamp(0.0, 1000.0) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect { left: 0, top: 0, right: 1920, bottom: 1040 };

    #[test]
    fn default_anchor_places_at_bottom_right_with_margin() {
        let r = place_banner(BannerAnchor::default(), (360.0, 100.0), 1.0, WORK);
        assert_eq!(r, Rect::from_xywh(1920 - 14 - 360, 1040 - 14 - 100, 360, 100));
    }

    #[test]
    fn snap_magnetizes_near_top_left_corner() {
        // Closer to the left edge (6 px) than to the top edge (21 px), both within CORNER_MAGNET_PX.
        let dragged = Rect::from_xywh(20, 35, 360, 100);
        let (anchor, rect) = snap_to_edge(dragged, WORK, 1.0);
        assert_eq!(anchor, BannerAnchor { edge: BannerEdge::Left, pos_milli: 0 });
        assert_eq!(rect, Rect::from_xywh(14, 14, 360, 100));
    }

    #[test]
    fn snap_magnetizes_near_top_center() {
        // Horizontal centre for width 360 inside [14 .. 1546] is x = 780
        let dragged = Rect::from_xywh(795, 20, 360, 100);
        let (anchor, rect) = snap_to_edge(dragged, WORK, 1.0);
        assert_eq!(anchor, BannerAnchor { edge: BannerEdge::Top, pos_milli: 500 });
        assert_eq!(rect.top, 14);
        assert!((rect.left - 780).abs() <= 1);
    }

    #[test]
    fn snap_preserves_arbitrary_position_along_right_edge() {
        let dragged = Rect::from_xywh(1500, 300, 360, 100);
        let (anchor, rect) = snap_to_edge(dragged, WORK, 1.0);
        assert_eq!(anchor.edge, BannerEdge::Right);
        assert!(anchor.pos_milli > 200 && anchor.pos_milli < 400, "got {}", anchor.pos_milli);
        assert_eq!(rect.right, 1920 - 14);
        assert!((rect.top - 300).abs() <= 2);
    }

    #[test]
    fn snap_bottom_edge_when_dragged_near_bottom_center() {
        let dragged = Rect::from_xywh(775, 910, 360, 100);
        let (anchor, rect) = snap_to_edge(dragged, WORK, 1.0);
        assert_eq!(anchor, BannerAnchor { edge: BannerEdge::Bottom, pos_milli: 500 });
        assert_eq!(rect.bottom, 1040 - 14);
    }

    #[test]
    fn edge_code_roundtrip() {
        for e in [BannerEdge::Left, BannerEdge::Right, BannerEdge::Top, BannerEdge::Bottom] {
            assert_eq!(BannerEdge::from_code(e.code()), e);
        }
        assert_eq!(BannerEdge::from_code("unknown"), BannerEdge::Right);
    }

    fn no_overlap(rects: &[Rect]) -> bool {
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let (a, b) = (rects[i], rects[j]);
                if a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top {
                    return false;
                }
            }
        }
        true
    }

    #[test]
    fn side_anchor_stacks_subsequent_banners_immediately_below_without_overlap() {
        let anchor = BannerAnchor::new(BannerEdge::Left, 200);
        let sizes = [(380.0, 110.0), (380.0, 120.0), (400.0, 115.0)];
        let rects = place_banner_stack(anchor, &sizes, 1.0, WORK);
        assert_eq!(rects.len(), 3);
        assert!(no_overlap(&rects), "stacked banners must never overlap: {rects:?}");
        assert_eq!(rects[0].left, 14);
        assert_eq!(rects[1].left, 14);
        assert_eq!(rects[2].left, 14);
        assert_eq!(rects[1].top, rects[0].bottom + 10, "second banner appears immediately below first");
        assert_eq!(rects[2].top, rects[1].bottom + 10, "third banner appears immediately below second");
    }

    #[test]
    fn bottom_corner_side_anchor_extends_upward_when_below_does_not_fit() {
        let anchor = BannerAnchor::new(BannerEdge::Right, 1000);
        let sizes = [(380.0, 120.0), (380.0, 120.0), (380.0, 120.0)];
        let rects = place_banner_stack(anchor, &sizes, 1.0, WORK);
        assert_eq!(rects.len(), 3);
        assert!(no_overlap(&rects));
        assert!(rects[1].bottom <= rects[0].top - 10, "when anchored at bottom corner, extends cleanly upward");
    }

    #[test]
    fn top_or_bottom_anchor_surrounds_screen_perimeter_without_blocking_center() {
        let anchor = BannerAnchor::new(BannerEdge::Top, 500);
        let sizes = [(380.0, 110.0); 5];
        let rects = place_banner_stack(anchor, &sizes, 1.0, WORK);
        assert!(rects.len() >= 4, "should place multiple simultaneous banners: {}", rects.len());
        assert!(no_overlap(&rects), "no overlap allowed: {rects:?}");
        // Every banner must hug the outer perimeter (top, left, or right edge) — never the middle of the screen.
        for r in &rects {
            let hugs_edge = r.top <= 20 || r.left <= 20 || r.right >= WORK.right - 20 || r.bottom >= WORK.bottom - 20;
            assert!(hugs_edge, "banner must stay on perimeter, got {r:?}");
        }
    }

    #[test]
    fn huge_burst_respects_max_visible_and_coverage_limit() {
        let anchor = BannerAnchor::new(BannerEdge::Left, 0);
        let sizes = [(440.0, 180.0); 10];
        let rects = place_banner_stack(anchor, &sizes, 1.0, WORK);
        assert!(rects.len() <= MAX_VISIBLE_BANNERS);
        assert!(no_overlap(&rects));
    }
}
