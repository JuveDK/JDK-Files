//! Pure geometry & adaptive fan-layout engine for JDK-Files' HUD Radial Menu.
//!
//! Automatically chooses between:
//! - [`RadialShape::Full360`] when all rings fit around the cursor inside the active monitor.
//! - [`RadialShape::EdgeFan`] (~196° fan opening inward) when the cursor is near one screen edge.
//! - [`RadialShape::CornerFan`] (~110° diagonal fan opening inward) when the cursor is in a corner.
//!
//! Supports up to [`MAX_RINGS`] (3) concentric rings so all taskbar / dock applications or context
//! actions remain visible without overlapping or clipping outside the monitor bounds.

use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

/// Maximum concentric radial levels supported by the HUD layout.
pub const MAX_RINGS: usize = 3;

/// Radius of the central HUD reticle around the cursor pivot (logical px).
pub const CORE_RADIUS: f32 = 26.0;

/// Radial gap between concentric rings (logical px).
pub const RING_GAP: f32 = 4.0;

/// Outer decorative margin for hover lift and subtle glow (logical px).
pub const OUTER_DECOR_PAD: f32 = 10.0;

/// Angular gap between adjacent wedges on the same ring (in logical px along mid-arc).
const SECTOR_GAP_PX: f32 = 3.0;

/// Axis-aligned rectangle in logical screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl ScreenRect {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self { left, top, right, bottom }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }
}

/// Which adaptive geometry mode was selected for the cursor position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadialShape {
    Full360,
    EdgeTop,
    EdgeBottom,
    EdgeLeft,
    EdgeRight,
    CornerTopLeft,
    CornerTopRight,
    CornerBottomLeft,
    CornerBottomRight,
}

impl RadialShape {
    /// Whether this shape spans a full 360° circle around the cursor.
    pub const fn is_full_circle(self) -> bool {
        matches!(self, Self::Full360)
    }

    /// Maximum items per concentric ring `[ring0, ring1, ring2]` for this shape.
    /// Every shape (360°, edge fan, and corner fan) fits ALL 36 icons across up to 3 rings;
    /// fans automatically expand their inner arc radius inward into free screen space so wedges
    /// never crowd or clip.
    pub const fn ring_caps(self) -> [usize; MAX_RINGS] {
        match self {
            Self::Full360 => [8, 12, 16],
            Self::EdgeTop | Self::EdgeBottom | Self::EdgeLeft | Self::EdgeRight => [9, 12, 15],
            Self::CornerTopLeft | Self::CornerTopRight | Self::CornerBottomLeft | Self::CornerBottomRight => [9, 12, 15],
        }
    }

    /// Total maximum items that fit across all 3 concentric rings in this shape.
    pub const fn max_items(self) -> usize {
        let c = self.ring_caps();
        c[0] + c[1] + c[2]
    }

    /// `(start_rad, sweep_rad)` in standard screen coordinates (+X right, +Y down, 0 = right, +PI/2 = down).
    pub fn arc_span(self) -> (f32, f32) {
        match self {
            Self::Full360 => (-FRAC_PI_2, TAU),
            Self::EdgeTop => fan_span(FRAC_PI_2, 196.0),
            Self::EdgeBottom => fan_span(-FRAC_PI_2, 196.0),
            Self::EdgeLeft => fan_span(0.0, 196.0),
            Self::EdgeRight => fan_span(PI, 196.0),
            Self::CornerTopLeft => fan_span(FRAC_PI_4, 112.0),
            Self::CornerTopRight => fan_span(3.0 * FRAC_PI_4, 112.0),
            Self::CornerBottomLeft => fan_span(-FRAC_PI_4, 112.0),
            Self::CornerBottomRight => fan_span(-3.0 * FRAC_PI_4, 112.0),
        }
    }
}

fn fan_span(center_rad: f32, sweep_deg: f32) -> (f32, f32) {
    let sweep = sweep_deg.to_radians();
    (center_rad - sweep * 0.5, sweep)
}

/// Geometry of a single interactive wedge in popup-local coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sector {
    /// Original item index (`0..item_count`).
    pub item_index: usize,
    /// Concentric ring index (`0`, `1`, or `2`).
    pub ring: usize,
    /// Visual start angle (radians, including half-gap inset).
    pub start_rad: f32,
    /// Visual end angle (radians, including half-gap inset).
    pub end_rad: f32,
    /// Hit-test start angle (radians, full slot boundary).
    pub hit_start_rad: f32,
    /// Hit-test end angle (radians, full slot boundary).
    pub hit_end_rad: f32,
    /// Inner radius of this wedge (logical px).
    pub inner_r: f32,
    /// Outer radius of this wedge (logical px).
    pub outer_r: f32,
    /// Mid-angle of this wedge (radians).
    pub mid_rad: f32,
    /// Center position `(x, y)` for the icon in popup-local coordinates.
    pub icon_pos: (f32, f32),
    /// Center position `(x, y)` for the short label in popup-local coordinates.
    pub label_pos: (f32, f32),
}

/// Result of pointer hit-testing inside the radial popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitResult {
    /// Pointer is inside the central HUD reticle (close / back).
    Core,
    /// Pointer is over sector `index` (index into [`RadialLayout::sectors`]).
    Sector(usize),
    /// Pointer is outside all active wedges.
    Outside,
}

/// Complete computed radial popup layout in screen and popup-local coordinates.
#[derive(Clone, Debug)]
pub struct RadialLayout {
    pub shape: RadialShape,
    /// Number of active concentric rings (`1..=3`).
    pub ring_count: usize,
    /// Popup window screen rectangle (guaranteed to stay inside the monitor bounds).
    pub window_rect: ScreenRect,
    /// Pivot `(x, y)` in popup-local coordinates (corresponds to the HUD center).
    pub pivot: (f32, f32),
    /// Radius of the central reticle.
    pub core_radius: f32,
    /// Outer radius of the outermost active ring.
    pub outer_radius: f32,
    /// Outer decorative ring radius.
    pub decor_radius: f32,
    /// `(start_rad, sweep_rad)` of the overall HUD arc.
    pub arc_span: (f32, f32),
    /// Radial bounds `(inner_r, outer_r)` for each active ring.
    pub ring_radii: Vec<(f32, f32)>,
    /// Laid-out sectors (at most `shape.max_items()`).
    pub sectors: Vec<Sector>,
    /// Number of input items that did not fit across 3 rings (caller may place a "More" trigger).
    pub overflow: usize,
}

impl RadialLayout {
    /// Computes the optimal 360° or adaptive edge/corner fan layout for `item_count` entries
    /// anchored at screen cursor `(cursor_x, cursor_y)` inside `screen` at 100% scale.
    pub fn compute(cursor_x: f32, cursor_y: f32, screen: ScreenRect, item_count: usize, compact_icons: bool) -> Self {
        Self::compute_scaled(cursor_x, cursor_y, screen, item_count, compact_icons, 1.0)
    }

    /// Computes the optimal 360° or adaptive edge/corner fan layout scaled by `scale` (`0.65..=1.45`).
    pub fn compute_scaled(cursor_x: f32, cursor_y: f32, screen: ScreenRect, item_count: usize, compact_icons: bool, scale: f32) -> Self {
        let scale = scale.clamp(0.65, 1.45);
        let core_r = CORE_RADIUS * scale;
        let ring_gap = RING_GAP * scale;
        let decor_pad = OUTER_DECOR_PAD * scale;
        let count = item_count.max(1);
        let probe_r = total_radius_for(count, RadialShape::Full360, compact_icons) * scale;
        let shape = choose_shape(cursor_x, cursor_y, screen, probe_r);
        let caps = shape.ring_caps();
        let counts = distribute_rings(count, caps);
        let ring_count = counts.iter().filter(|&&n| n > 0).count().max(1);
        let placed: usize = counts.iter().sum();
        let overflow = item_count.saturating_sub(placed);

        let thickness = ring_thickness(ring_count, compact_icons) * scale;
        let arc_span = shape.arc_span();
        // Expand the inner start radius dynamically for narrow fans so every icon on ring 0
        // keeps comfortable spacing even when all 36 icons are displayed in a corner.
        let min_arc_px = (if compact_icons { 28.0 } else { 34.0 }) * scale;
        let n0 = counts[0].max(1) as f32;
        let min_mid_r = (n0 * min_arc_px) / arc_span.1.max(0.5);
        let base_inner = if shape.is_full_circle() {
            core_r + ring_gap
        } else {
            (min_mid_r - thickness * 0.5).clamp(core_r + ring_gap, 124.0 * scale)
        };
        let mut ring_radii = Vec::with_capacity(ring_count);
        let mut r = base_inner;
        for _ in 0..ring_count {
            let inner = r;
            let outer = r + thickness;
            ring_radii.push((inner, outer));
            r = outer + ring_gap;
        }
        let outer_radius = ring_radii.last().map_or(base_inner + thickness, |&(_, o)| o);
        let decor_radius = outer_radius + decor_pad;

        // Compute tight bounding box around pivot (0, 0) covering the core + active arc + outer decor.
        let (min_x, min_y, max_x, max_y) = arc_bounds(arc_span.0, arc_span.1, decor_radius, core_r + decor_pad);
        let win_w = (max_x - min_x).ceil().min(screen.width().max(120.0));
        let win_h = (max_y - min_y).ceil().min(screen.height().max(120.0));

        // Position popup so pivot lands on the cursor, then clamp strictly inside `screen`.
        let desired_left = cursor_x + min_x;
        let desired_top = cursor_y + min_y;
        let max_left = (screen.right - win_w).max(screen.left);
        let max_top = (screen.bottom - win_h).max(screen.top);
        let left = desired_left.clamp(screen.left, max_left);
        let top = desired_top.clamp(screen.top, max_top);
        let window_rect = ScreenRect::new(left, top, left + win_w, top + win_h);
        let pivot = (-min_x, -min_y);

        let mut sectors = Vec::with_capacity(placed);
        let mut item_idx = 0usize;
        for (ring, &n_in_ring) in counts.iter().enumerate() {
            if n_in_ring == 0 {
                continue;
            }
            let (inner_r, outer_r) = ring_radii[ring];
            let mid_r = (inner_r + outer_r) * 0.5;
            let slot_sweep = arc_span.1 / (n_in_ring as f32);
            let half_gap_rad = ((SECTOR_GAP_PX * 0.5 * scale) / mid_r.max(1.0)).min(slot_sweep * 0.22);
            // Offset ring 0 slightly so slot 0 sits cleanly at the top in 360° mode.
            let base_start = if shape.is_full_circle() { arc_span.0 - slot_sweep * 0.5 } else { arc_span.0 };
            for slot in 0..n_in_ring {
                let hit_start = base_start + (slot as f32) * slot_sweep;
                let hit_end = hit_start + slot_sweep;
                let start_rad = hit_start + half_gap_rad;
                let end_rad = (hit_end - half_gap_rad).max(start_rad + 0.01);
                let mid_rad = (hit_start + hit_end) * 0.5;
                let icon_r = mid_r;
                let label_r = outer_r;
                let (sin_m, cos_m) = mid_rad.sin_cos();
                sectors.push(Sector {
                    item_index: item_idx,
                    ring,
                    start_rad,
                    end_rad,
                    hit_start_rad: hit_start,
                    hit_end_rad: hit_end,
                    inner_r,
                    outer_r,
                    mid_rad,
                    icon_pos: (pivot.0 + cos_m * icon_r, pivot.1 + sin_m * icon_r),
                    label_pos: (pivot.0 + cos_m * label_r, pivot.1 + sin_m * label_r),
                });
                item_idx += 1;
            }
        }

        Self {
            shape,
            ring_count,
            window_rect,
            pivot,
            core_radius: core_r,
            outer_radius,
            decor_radius,
            arc_span,
            ring_radii,
            sectors,
            overflow,
        }
    }

    /// Hit-tests popup-local coordinates `(x, y)` in O(sectors) with exact polar math.
    pub fn hit_test(&self, x: f32, y: f32) -> HitResult {
        let dx = x - self.pivot.0;
        let dy = y - self.pivot.1;
        let dist = dx.hypot(dy);
        if dist <= self.core_radius {
            return HitResult::Core;
        }
        if dist > self.outer_radius + 10.0 {
            return HitResult::Outside;
        }
        let angle = dy.atan2(dx);
        for (idx, s) in self.sectors.iter().enumerate() {
            let inner = (s.inner_r - RING_GAP * 0.5).max(self.core_radius);
            let outer = s.outer_r + RING_GAP * 0.5;
            if dist >= inner && dist <= outer && angle_in_span(angle, s.hit_start_rad, s.hit_end_rad) {
                return HitResult::Sector(idx);
            }
        }
        HitResult::Outside
    }
}

/// Chooses `Full360`, an `Edge*` fan, or a `Corner*` fan depending on monitor margins around cursor.
pub fn choose_shape(cx: f32, cy: f32, screen: ScreenRect, needed_r: f32) -> RadialShape {
    // Allow a small 14 px grace tolerance so slight proximity doesn't jitter unnecessarily.
    let threshold = (needed_r - 14.0).max(CORE_RADIUS + 40.0);
    let near_left = (cx - screen.left) < threshold;
    let near_right = (screen.right - cx) < threshold;
    let near_top = (cy - screen.top) < threshold;
    let near_bottom = (screen.bottom - cy) < threshold;

    match (near_left, near_right, near_top, near_bottom) {
        (true, false, true, false) => RadialShape::CornerTopLeft,
        (false, true, true, false) => RadialShape::CornerTopRight,
        (true, false, false, true) => RadialShape::CornerBottomLeft,
        (false, true, false, true) => RadialShape::CornerBottomRight,
        (true, false, false, false) => RadialShape::EdgeLeft,
        (false, true, false, false) => RadialShape::EdgeRight,
        (false, false, true, false) => RadialShape::EdgeTop,
        (false, false, false, true) => RadialShape::EdgeBottom,
        _ => RadialShape::Full360,
    }
}

/// Distributes `count` items across up to 3 concentric rings without exceeding `caps`.
pub fn distribute_rings(count: usize, caps: [usize; MAX_RINGS]) -> [usize; MAX_RINGS] {
    let mut out = [0usize; MAX_RINGS];
    let mut left = count;
    for i in 0..MAX_RINGS {
        if left == 0 {
            break;
        }
        let take = left.min(caps[i]);
        out[i] = take;
        left -= take;
    }
    out
}

fn ring_thickness(ring_count: usize, compact_icons: bool) -> f32 {
    match (ring_count, compact_icons) {
        (1, false) => 48.0,
        (1, true) => 44.0,
        (2, false) => 44.0,
        (2, true) => 40.0,
        (_, false) => 40.0,
        (_, true) => 36.0,
    }
}

fn total_radius_for(count: usize, shape: RadialShape, compact_icons: bool) -> f32 {
    let counts = distribute_rings(count, shape.ring_caps());
    let rings = counts.iter().filter(|&&n| n > 0).count().max(1);
    let t = ring_thickness(rings, compact_icons);
    CORE_RADIUS + (rings as f32) * (t + RING_GAP) + OUTER_DECOR_PAD
}

fn arc_bounds(start_rad: f32, sweep_rad: f32, outer_r: f32, core_pad_r: f32) -> (f32, f32, f32, f32) {
    if sweep_rad >= TAU - 0.01 {
        return (-outer_r, -outer_r, outer_r, outer_r);
    }
    let mut min_x = -core_pad_r;
    let mut max_x = core_pad_r;
    let mut min_y = -core_pad_r;
    let mut max_y = core_pad_r;
    let steps = 48usize;
    for i in 0..=steps {
        let a = start_rad + sweep_rad * (i as f32 / steps as f32);
        let (s, c) = a.sin_cos();
        let x = c * outer_r;
        let y = s * outer_r;
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    (min_x - 6.0, min_y - 6.0, max_x + 6.0, max_y + 6.0)
}

/// Checks whether `angle` falls inside `[start, end]` modulo `TAU` (with `end >= start`).
fn angle_in_span(angle: f32, start: f32, end: f32) -> bool {
    let span = end - start;
    if span >= TAU - 1e-4 {
        return true;
    }
    let delta = (angle - start).rem_euclid(TAU);
    delta <= span + 1e-4
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: ScreenRect = ScreenRect::new(0.0, 0.0, 1920.0, 1080.0);

    #[test]
    fn center_cursor_uses_full_360_and_fits_in_screen() {
        let layout = RadialLayout::compute(960.0, 540.0, HD, 8, false);
        assert_eq!(layout.shape, RadialShape::Full360);
        assert_eq!(layout.ring_count, 1);
        assert_eq!(layout.sectors.len(), 8);
        assert_eq!(layout.overflow, 0);
        assert!(layout.window_rect.left >= HD.left);
        assert!(layout.window_rect.right <= HD.right);
        assert!(layout.window_rect.top >= HD.top);
        assert!(layout.window_rect.bottom <= HD.bottom);
    }

    #[test]
    fn edges_and_corners_switch_automatically_to_inward_fans() {
        assert_eq!(RadialLayout::compute(960.0, 20.0, HD, 8, false).shape, RadialShape::EdgeTop);
        assert_eq!(RadialLayout::compute(960.0, 1060.0, HD, 8, false).shape, RadialShape::EdgeBottom);
        assert_eq!(RadialLayout::compute(20.0, 540.0, HD, 8, false).shape, RadialShape::EdgeLeft);
        assert_eq!(RadialLayout::compute(1900.0, 540.0, HD, 8, false).shape, RadialShape::EdgeRight);

        assert_eq!(RadialLayout::compute(18.0, 18.0, HD, 8, false).shape, RadialShape::CornerTopLeft);
        assert_eq!(RadialLayout::compute(1900.0, 18.0, HD, 8, false).shape, RadialShape::CornerTopRight);
        assert_eq!(RadialLayout::compute(18.0, 1062.0, HD, 8, false).shape, RadialShape::CornerBottomLeft);
        assert_eq!(RadialLayout::compute(1900.0, 1062.0, HD, 8, false).shape, RadialShape::CornerBottomRight);

        // Verify corner popup displays ALL 36 icons without overflow and stays 100% inside the screen.
        let corner = RadialLayout::compute(8.0, 1072.0, HD, 36, true);
        assert_eq!(corner.shape, RadialShape::CornerBottomLeft);
        assert_eq!(corner.ring_count, 3);
        assert_eq!(corner.sectors.len(), 36);
        assert_eq!(corner.overflow, 0);
        assert!(corner.window_rect.left >= HD.left - 0.5);
        assert!(corner.window_rect.bottom <= HD.bottom + 0.5);

        let edge = RadialLayout::compute(960.0, 1070.0, HD, 36, true);
        assert_eq!(edge.shape, RadialShape::EdgeBottom);
        assert_eq!(edge.ring_count, 3);
        assert_eq!(edge.sectors.len(), 36);
        assert_eq!(edge.overflow, 0);
        assert!(edge.window_rect.bottom <= HD.bottom + 0.5);
    }

    #[test]
    fn taskbar_apps_distribute_up_to_three_concentric_rings() {
        let one = RadialLayout::compute(960.0, 540.0, HD, 8, true);
        assert_eq!(one.ring_count, 1);

        let two = RadialLayout::compute(960.0, 540.0, HD, 18, true);
        assert_eq!(two.ring_count, 2);
        assert_eq!(two.sectors.len(), 18);

        let three = RadialLayout::compute(960.0, 540.0, HD, 32, true);
        assert_eq!(three.ring_count, 3);
        assert_eq!(three.sectors.len(), 32);
        assert_eq!(three.overflow, 0);

        let capped = RadialLayout::compute(960.0, 540.0, HD, 40, true);
        assert_eq!(capped.ring_count, 3);
        assert_eq!(capped.sectors.len(), 36);
        assert_eq!(capped.overflow, 4);
    }

    #[test]
    fn hit_test_matches_core_every_sector_and_outside() {
        let layout = RadialLayout::compute(960.0, 540.0, HD, 16, true);
        assert_eq!(layout.hit_test(layout.pivot.0, layout.pivot.1), HitResult::Core);
        for (i, s) in layout.sectors.iter().enumerate() {
            assert_eq!(layout.hit_test(s.icon_pos.0, s.icon_pos.1), HitResult::Sector(i), "sector {i} missed");
        }
        assert_eq!(layout.hit_test(layout.pivot.0 + layout.outer_radius + 30.0, layout.pivot.1), HitResult::Outside);
    }

    #[test]
    fn compute_scaled_adjusts_radii_and_keeps_bounds_inside_screen() {
        let small = RadialLayout::compute_scaled(960.0, 540.0, HD, 16, true, 0.75);
        let normal = RadialLayout::compute_scaled(960.0, 540.0, HD, 16, true, 1.0);
        let large = RadialLayout::compute_scaled(960.0, 540.0, HD, 16, true, 1.35);
        assert!(small.outer_radius < normal.outer_radius);
        assert!(large.outer_radius > normal.outer_radius);
        assert!(large.window_rect.left >= HD.left && large.window_rect.right <= HD.right);
        assert!(large.window_rect.top >= HD.top && large.window_rect.bottom <= HD.bottom);
    }
}
