//! Pure glass-shatter & spiderweb-crackle triangulation and 3D backward-receding perspective physics.
//!
//! Supports two modes:
//! - [`ShatterStyle::Shatter`]: splits a window/menu into 252 irregular triangular glass shards that
//!   separate, tumble in 3D, and recede into `+Z` with live background-tinted beveled edges.
//! - [`ShatterStyle::Crackle`]: fractures the pane into 3× denser spiderweb facets (768 triangles)
//!   WITHOUT separating them — the intact fractured glass pane recedes smoothly into `+Z` while
//!   high-contrast luminous fissures tinted with the live desktop background race across the glass.

/// Visual style of the window/menu close glass disintegration animation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ShatterStyle {
    /// Separate tumbling glass shards flying backward in 3D (252 shards).
    Shatter,
    /// Intact spiderweb-cracked glass with 3× denser high-contrast fissures receding backward without separating (768 facets).
    #[default]
    Crackle,
}

/// One GPU vertex emitted for Direct3D 11 (`48 bytes`, 4-byte aligned).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShardVertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub bary: [f32; 2],
    pub tint: [f32; 3],
    pub alpha: f32,
    pub crack: f32,
    pub mode: f32,
}

/// One triangular glass shard/facet in local window pixel space (`0..w`, `0..h`).
#[derive(Clone, Copy, Debug)]
pub struct Shard {
    /// Centroid in window-local pixels.
    pub cx: f32,
    pub cy: f32,
    /// Three triangle corners relative to `(cx, cy)` in pixels.
    pub local: [[f32; 2]; 3],
    /// Texture UV coordinates in `[0..1]` for the three corners.
    pub uvs: [[f32; 2]; 3],
    /// Outward scatter velocity (px/s, used by `Shatter`).
    pub vx: f32,
    pub vy: f32,
    /// Backward depth recession velocity (units/s into +Z).
    pub vz: f32,
    /// 3D tumble angular velocities (rad/s, used by `Shatter`).
    pub rx: f32,
    pub ry: f32,
    pub rz: f32,
    /// Crack-wave start delay (seconds).
    pub delay: f32,
    /// Per-facet subtle specular shimmer factor (`0.75..1.25`).
    pub sheen: f32,
}

/// Perspective focal distance (in virtual Z units).
const FOCAL: f32 = 520.0;
/// Barycentric coordinates for the 3 vertices of every triangle (`b3 = 1 - x - y`).
const BARY: [[f32; 2]; 3] = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];

/// Deterministic fast hash in `[0.0, 1.0)` for reproducible organic shard jitter.
fn hash01(seed: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 13;
    x = x.wrapping_mul(0xC2B2_AE35);
    x ^= x >> 16;
    (x & 0x00FF_FFFF) as f32 / 16_777_216.0
}

/// Builds an irregular glass-shard mesh covering `(w, h)` pixels (`cols * rows * 2` shards).
/// `impact` is the normalised `[0..1, 0..1]` fracture origin (e.g. cursor position or `(0.5, 0.5)` centre).
pub fn generate_shards(w: f32, h: f32, cols: usize, rows: usize, impact: (f32, f32)) -> Vec<Shard> {
    let cols = cols.max(2);
    let rows = rows.max(2);
    let w = w.max(1.0);
    let h = h.max(1.0);

    // Perturbed interior grid points; boundary points stay pinned on the rectangle edges.
    let stride = cols + 1;
    let mut pts = Vec::with_capacity(stride * (rows + 1));
    let dx = w / cols as f32;
    let dy = h / rows as f32;
    for r in 0..=rows {
        for c in 0..=cols {
            let id = (r * 97 + c * 31 + 17) as u32;
            let jx = if c == 0 || c == cols { 0.0 } else { (hash01(id) - 0.5) * dx * 0.72 };
            let jy = if r == 0 || r == rows { 0.0 } else { (hash01(id.wrapping_add(13)) - 0.5) * dy * 0.72 };
            let x = (c as f32 * dx + jx).clamp(0.0, w);
            let y = (r as f32 * dy + jy).clamp(0.0, h);
            pts.push([x, y]);
        }
    }

    let ix = impact.0.clamp(0.0, 1.0) * w;
    let iy = impact.1.clamp(0.0, 1.0) * h;
    let max_dist = (w * w + h * h).sqrt().max(1.0);

    let mut shards = Vec::with_capacity(cols * rows * 2);
    let mut sid: u32 = 1;
    for r in 0..rows {
        for c in 0..cols {
            let p00 = pts[r * stride + c];
            let p10 = pts[r * stride + c + 1];
            let p01 = pts[(r + 1) * stride + c];
            let p11 = pts[(r + 1) * stride + c + 1];
            // Alternate split diagonal organically for glass-like jagged triangles.
            let flip = hash01(sid.wrapping_mul(7)) > 0.5;
            let tris = if flip {
                [[p00, p10, p11], [p00, p11, p01]]
            } else {
                [[p00, p10, p01], [p10, p11, p01]]
            };
            for tri in tris {
                shards.push(make_shard(tri, w, h, ix, iy, max_dist, sid));
                sid = sid.wrapping_add(1);
            }
        }
    }
    shards
}

fn make_shard(tri: [[f32; 2]; 3], w: f32, h: f32, ix: f32, iy: f32, max_dist: f32, seed: u32) -> Shard {
    let cx = (tri[0][0] + tri[1][0] + tri[2][0]) / 3.0;
    let cy = (tri[0][1] + tri[1][1] + tri[2][1]) / 3.0;
    let local = [
        [tri[0][0] - cx, tri[0][1] - cy],
        [tri[1][0] - cx, tri[1][1] - cy],
        [tri[2][0] - cx, tri[2][1] - cy],
    ];
    let uvs = [
        [tri[0][0] / w, tri[0][1] / h],
        [tri[1][0] / w, tri[1][1] / h],
        [tri[2][0] / w, tri[2][1] / h],
    ];

    let r1 = hash01(seed.wrapping_mul(3) + 1);
    let r2 = hash01(seed.wrapping_mul(3) + 2);
    let r3 = hash01(seed.wrapping_mul(3) + 3);
    let r4 = hash01(seed.wrapping_mul(5) + 7);

    let dx_imp = cx - ix;
    let dy_imp = cy - iy;
    let dist = (dx_imp * dx_imp + dy_imp * dy_imp).sqrt();
    let dist_norm = (dist / max_dist).clamp(0.0, 1.0);
    let (dir_x, dir_y) = if dist > 1.0 { (dx_imp / dist, dy_imp / dist) } else { (r1 - 0.5, r2 - 0.5) };

    let burst = 32.0 + (1.0 - dist_norm) * 60.0 + r1 * 34.0;
    let vx = dir_x * burst + (r2 - 0.5) * 26.0;
    let vy = dir_y * burst + (r3 - 0.5) * 26.0 + 18.0 * r4;
    let vz = 680.0 + (1.0 - dist_norm) * 440.0 + r4 * 360.0;

    let rx = (r1 - 0.5) * 5.2;
    let ry = (r2 - 0.5) * 5.2;
    let rz = (r3 - 0.5) * 2.8;
    let delay = dist_norm * 0.032;
    let sheen = 0.78 + r4 * 0.44;

    Shard { cx, cy, local, uvs, vx, vy, vz, rx, ry, rz, delay, sheen }
}

/// Projects all visible shards at elapsed time `t_sec` into NDC `[-1, 1]` vertices for an overlay
/// canvas of `(canvas_w, canvas_h)` where the original window starts at `(pad, pad)` with size `(win_w, win_h)`.
#[allow(clippy::too_many_arguments)]
pub fn build_frame_vertices(
    shards: &[Shard],
    t_sec: f32,
    dur_sec: f32,
    win_w: f32,
    win_h: f32,
    pad: f32,
    style: ShatterStyle,
    bg_tint: [f32; 3],
    out: &mut Vec<ShardVertex>,
) {
    out.clear();
    let canvas_w = (win_w + pad * 2.0).max(1.0);
    let canvas_h = (win_h + pad * 2.0).max(1.0);
    let van_x = win_w * 0.5;
    let van_y = win_h * 0.5;

    match style {
        ShatterStyle::Crackle => {
            let u_pane = (t_sec / dur_sec.max(0.05)).clamp(0.0, 1.0);
            if u_pane >= 1.0 {
                return;
            }
            // Intact fractured pane recedes rapidly backward into +Z and fades briskly to free GPU/CPU early.
            let ease = u_pane * u_pane;
            let z_pane = 760.0 * ease;
            let persp = FOCAL / (FOCAL + z_pane);
            let alpha = (1.0 - u_pane).powf(2.0).clamp(0.0, 1.0);
            if alpha < 0.015 {
                return;
            }

            for s in shards {
                // High-contrast spiderweb crack wave racing almost immediately from the impact point.
                let wave = ((t_sec - s.delay) / 0.024).clamp(0.0, 1.0);
                // Initial bright flash right as the crack forms, settling into strong luminous fissures.
                let flash = if wave > 0.0 { (1.0 - u_pane * 0.35) * s.sheen } else { 0.0 };
                let crack = (wave * flash).clamp(0.0, 1.35);

                for k in 0..3 {
                    let wx = s.cx + s.local[k][0];
                    let wy = s.cy + s.local[k][1];
                    let px = van_x + (wx - van_x) * persp + pad;
                    let py = van_y + (wy - van_y) * persp + pad;
                    let ndc_x = (px / canvas_w) * 2.0 - 1.0;
                    let ndc_y = 1.0 - (py / canvas_h) * 2.0;

                    out.push(ShardVertex {
                        pos: [ndc_x, ndc_y],
                        uv: s.uvs[k],
                        bary: BARY[k],
                        tint: bg_tint,
                        alpha,
                        crack,
                        mode: 1.0,
                    });
                }
            }
        }
        ShatterStyle::Shatter => {
            for s in shards {
                let active_dur = (dur_sec - s.delay).max(0.05);
                let u = ((t_sec - s.delay) / active_dur).clamp(0.0, 1.0);
                if u >= 1.0 {
                    continue;
                }
                let ease = u * u;
                let z_center = s.vz * ease;
                let alpha = (1.0 - u).powf(1.9).clamp(0.0, 1.0);
                if alpha < 0.015 {
                    continue;
                }
                let crack = if u > 0.0 { ((1.0 - u * 0.65) * 0.85 * s.sheen).clamp(0.0, 1.1) } else { 0.0 };

                let world_cx = s.cx + s.vx * ease;
                let world_cy = s.cy + s.vy * ease;

                let (sx, cx_a) = (s.rx * ease).sin_cos();
                let (sy, cy_a) = (s.ry * ease).sin_cos();
                let (sz, cz_a) = (s.rz * ease).sin_cos();

                for k in 0..3 {
                    let lx = s.local[k][0];
                    let ly = s.local[k][1];
                    let x1 = lx * cz_a - ly * sz;
                    let y1 = lx * sz + ly * cz_a;
                    let x2 = x1 * cy_a;
                    let z2 = -x1 * sy;
                    let y3 = y1 * cx_a - z2 * sx;
                    let z3 = y1 * sx + z2 * cx_a;

                    let vz = (z_center + z3).max(-FOCAL * 0.4);
                    let persp = FOCAL / (FOCAL + vz);

                    let px = van_x + (world_cx + x2 - van_x) * persp + pad;
                    let py = van_y + (world_cy + y3 - van_y) * persp + pad;

                    let ndc_x = (px / canvas_w) * 2.0 - 1.0;
                    let ndc_y = 1.0 - (py / canvas_h) * 2.0;

                    out.push(ShardVertex {
                        pos: [ndc_x, ndc_y],
                        uv: s.uvs[k],
                        bary: BARY[k],
                        tint: bg_tint,
                        alpha,
                        crack,
                        mode: 0.0,
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_expected_shard_count_and_valid_uvs() {
        let shards = generate_shards(800.0, 600.0, 24, 16, (0.95, 0.05));
        assert_eq!(shards.len(), 768);
        for s in &shards {
            assert!(s.vz > 400.0, "shards must recede backward into +Z");
            for uv in s.uvs {
                assert!((0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1]));
            }
        }
    }

    #[test]
    fn shards_recede_toward_center_and_fade_out_completely() {
        let shards = generate_shards(800.0, 600.0, 8, 6, (0.5, 0.5));
        let mut v0 = Vec::new();
        let mut v_mid = Vec::new();
        let mut v_end = Vec::new();
        let tint = [0.2, 0.45, 0.8];
        build_frame_vertices(&shards, 0.0, 0.42, 800.0, 600.0, 24.0, ShatterStyle::Shatter, tint, &mut v0);
        build_frame_vertices(&shards, 0.25, 0.42, 800.0, 600.0, 24.0, ShatterStyle::Shatter, tint, &mut v_mid);
        build_frame_vertices(&shards, 0.45, 0.42, 800.0, 600.0, 24.0, ShatterStyle::Shatter, tint, &mut v_end);

        assert_eq!(v0.len(), shards.len() * 3);
        assert!(v0.iter().all(|v| (v.alpha - 1.0).abs() < 1e-4));
        assert!(v_mid.iter().all(|v| v.alpha > 0.0 && v.alpha < 0.8));
        assert!(v_end.is_empty(), "all shards vanish once duration elapses");

        let mean_r = |verts: &[ShardVertex]| -> f32 {
            verts.iter().map(|v| (v.pos[0] * v.pos[0] + v.pos[1] * v.pos[1]).sqrt()).sum::<f32>() / verts.len() as f32
        };
        assert!(mean_r(&v_mid) < mean_r(&v0), "receding shards must contract toward the back");
    }

    #[test]
    fn crackle_keeps_pane_intact_with_luminous_fissures_and_recedes_backward() {
        let shards = generate_shards(800.0, 600.0, 24, 16, (0.5, 0.5));
        let mut v0 = Vec::new();
        let mut v_mid = Vec::new();
        let mut v_end = Vec::new();
        let tint = [0.15, 0.55, 0.85];
        build_frame_vertices(&shards, 0.0, 0.42, 800.0, 600.0, 24.0, ShatterStyle::Crackle, tint, &mut v0);
        build_frame_vertices(&shards, 0.16, 0.42, 800.0, 600.0, 24.0, ShatterStyle::Crackle, tint, &mut v_mid);
        build_frame_vertices(&shards, 0.44, 0.42, 800.0, 600.0, 24.0, ShatterStyle::Crackle, tint, &mut v_end);

        assert_eq!(v0.len(), 768 * 3);
        assert_eq!(v_mid.len(), 768 * 3);
        assert!(v_end.is_empty());
        assert!(v_mid.iter().all(|v| v.mode > 0.5 && v.crack > 0.5 && v.tint == tint));
        // Adjacent triangles sharing the first cell's diagonal must keep identical projected positions (zero separation).
        assert!((v_mid[0].pos[0] - v_mid[3].pos[0]).abs() < 1e-5);
        assert!((v_mid[0].pos[1] - v_mid[3].pos[1]).abs() < 1e-5);
    }

    #[test]
    fn fast_240ms_disintegration_vanishes_quickly_and_culls_nearly_invisible_frames() {
        let shards = generate_shards(800.0, 600.0, 8, 6, (0.5, 0.5));
        let mut v_mid = Vec::new();
        let mut v_late = Vec::new();
        let tint = [0.2, 0.5, 0.8];
        build_frame_vertices(&shards, 0.12, 0.24, 800.0, 600.0, 24.0, ShatterStyle::Crackle, tint, &mut v_mid);
        build_frame_vertices(&shards, 0.22, 0.24, 800.0, 600.0, 24.0, ShatterStyle::Crackle, tint, &mut v_late);
        assert!(!v_mid.is_empty());
        assert!(v_mid[0].alpha <= 0.30, "halfway through 240 ms crackle should already be fading briskly: {}", v_mid[0].alpha);
        assert!(v_late.is_empty(), "near-invisible tail (<1.5% alpha) is culled early to save GPU/CPU");
    }
}
