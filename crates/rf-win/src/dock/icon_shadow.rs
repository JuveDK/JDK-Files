//! A soft shadow layer for an icon bitmap, drawn under the icon so a white or light grey icon still shows on light glass. Pure: a
//! bitmap in, a bitmap out.
//!
//! The layer is as big as the icon, black, and its alpha is the icon's alpha moved down and blurred, times [`STRENGTH`]. The pictures
//! are straight alpha (as `resample` makes them), and black is the same straight or premultiplied, so the layer fits either.

use crate::thumbs::Bgra;

/// The shadow's darkest alpha, as a share of full.
pub const STRENGTH: f32 = 0.35;

/// How far the shadow falls and how far it is blurred, in px, for an icon `h` px tall: a 16 px tray icon 1 and 1, a 48 to 64 px
/// dock icon 2 and 2.
fn reach(h: u32) -> usize {
    (((h + 16) / 32) as usize).max(1)
}

/// A box blur of radius `r` along one line (outside the line is transparent).
fn blur_line(src: &[f32], dst: &mut [f32], r: usize) {
    let n = src.len();
    let k = (2 * r + 1) as f32;
    for (i, d) in dst.iter_mut().enumerate() {
        *d = src[i.saturating_sub(r)..(i + r + 1).min(n)].iter().sum::<f32>() / k;
    }
}

/// The shadow of `src`: the same size, black, with the icon's alpha moved down and blurred (two box passes along each axis).
pub fn shadow(src: &Bgra) -> Bgra {
    let (w, h) = (src.width as usize, src.height as usize);
    let mut out = Bgra { width: src.width, height: src.height, data: vec![0; w * h * 4] };
    if w == 0 || h == 0 || src.data.len() < w * h * 4 {
        return out;
    }
    let r = reach(src.height);
    let mut a = vec![0f32; w * h];
    for y in r..h {
        for x in 0..w {
            a[y * w + x] = src.data[((y - r) * w + x) * 4 + 3] as f32;
        }
    }
    let mut tmp = vec![0f32; w.max(h)];
    let mut line = vec![0f32; w.max(h)];
    for _ in 0..2 {
        for row in a.chunks_exact_mut(w) {
            blur_line(row, &mut tmp[..w], r);
            row.copy_from_slice(&tmp[..w]);
        }
        for x in 0..w {
            for y in 0..h {
                line[y] = a[y * w + x];
            }
            blur_line(&line[..h], &mut tmp[..h], r);
            for y in 0..h {
                a[y * w + x] = tmp[y];
            }
        }
    }
    for (px, v) in out.data.chunks_exact_mut(4).zip(&a) {
        px[3] = (v * STRENGTH).round() as u8;
    }
    out
}

/// Precomputed silhouette aura alpha mask derived from an icon's real transparency shape.
/// Includes `pad` pixels of breathing room around every edge so full-bleed icons never clip their contour glow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuraMask {
    pub width: u32,
    pub height: u32,
    pub src_width: u32,
    pub src_height: u32,
    pub pad: u32,
    pub alpha: Vec<u8>,
}

impl AuraMask {
    /// Horizontal padding expressed as a fraction of the icon's own width.
    pub fn pad_frac_x(&self) -> f32 {
        if self.src_width == 0 { 0.0 } else { self.pad as f32 / self.src_width as f32 }
    }

    /// Vertical padding expressed as a fraction of the icon's own height.
    pub fn pad_frac_y(&self) -> f32 {
        if self.src_height == 0 { 0.0 } else { self.pad as f32 / self.src_height as f32 }
    }
}

/// Circular morphological dilation of `src` (`w` × `h`) by radius `r` pixels.
fn dilate_disc(src: &[f32], w: usize, h: usize, r: usize) -> Vec<f32> {
    if r == 0 {
        return src.to_vec();
    }
    let ri = r as isize;
    let r2 = (r * r) as isize;
    let mut offsets: Vec<(isize, isize)> = Vec::new();
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            if dx * dx + dy * dy <= r2 {
                offsets.push((dx, dy));
            }
        }
    }
    let mut out = vec![0.0f32; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut best = 0.0f32;
            for &(dx, dy) in &offsets {
                let nx = x as isize + dx;
                let ny = y as isize + dy;
                if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                    let v = src[ny as usize * w + nx as usize];
                    if v > best {
                        best = v;
                    }
                }
            }
            out[y * w + x] = best;
        }
    }
    out
}

/// Computes a smooth, silhouette-hugging contour aura alpha mask for `src`.
/// Expands the icon's exact alpha shape outward with circular dilation and softens it with two
/// separable box-blur passes inside a padded canvas so the glow wraps cleanly around every curve.
pub fn aura_mask(src: &Bgra) -> AuraMask {
    let (sw, sh) = (src.width as usize, src.height as usize);
    if sw == 0 || sh == 0 || src.data.len() < sw * sh * 4 {
        return AuraMask { width: 0, height: 0, src_width: src.width, src_height: src.height, pad: 0, alpha: Vec::new() };
    }
    let side = sw.max(sh);
    let dil_r = ((side + 14) / 28).clamp(1, 3);
    let blur_r = ((side + 8) / 16).clamp(2, 5);
    // Total reach of circular dilation + 2 separable box-blur passes is `dil_r + 2 * blur_r`.
    // Adding 2 px guarantees every outer boundary pixel is strictly 0 alpha (zero square-frame cutoff).
    let pad = dil_r + 2 * blur_r + 2;
    let (w, h) = (sw + 2 * pad, sh + 2 * pad);
    let mut base = vec![0.0f32; w * h];
    for y in 0..sh {
        for x in 0..sw {
            base[(y + pad) * w + (x + pad)] = src.data[(y * sw + x) * 4 + 3] as f32;
        }
    }
    let mut a = dilate_disc(&base, w, h, dil_r);
    let mut tmp = vec![0.0f32; w.max(h)];
    let mut line = vec![0.0f32; w.max(h)];
    for _ in 0..2 {
        for row in a.chunks_exact_mut(w) {
            blur_line(row, &mut tmp[..w], blur_r);
            row.copy_from_slice(&tmp[..w]);
        }
        for x in 0..w {
            for y in 0..h {
                line[y] = a[y * w + x];
            }
            blur_line(&line[..h], &mut tmp[..h], blur_r);
            for y in 0..h {
                a[y * w + x] = tmp[y];
            }
        }
    }
    // Gentle contour boost so thin strokes and outer silhouette edges read crisply over semi-transparent glass.
    let alpha = a
        .into_iter()
        .map(|v| {
            let norm = (v / 255.0).clamp(0.0, 1.0);
            if norm <= 0.002 { 0 } else { (norm.powf(0.68) * 255.0).round().clamp(0.0, 255.0) as u8 }
        })
        .collect();
    AuraMask {
        width: w as u32,
        height: h as u32,
        src_width: src.width,
        src_height: src.height,
        pad: pad as u32,
        alpha,
    }
}

/// Tints an [`AuraMask`] with straight-alpha BGRA colour `[r, g, b]` scaled by `opacity` (`0.0..=1.0`).
pub fn tint_aura(mask: &AuraMask, rgb: [u8; 3], opacity: f32) -> Bgra {
    let op = opacity.clamp(0.0, 1.0);
    let (r, g, b) = (rgb[0], rgb[1], rgb[2]);
    let mut data = vec![0u8; mask.alpha.len() * 4];
    for (px, &a) in data.chunks_exact_mut(4).zip(&mask.alpha) {
        let out_a = (f32::from(a) * op).round().clamp(0.0, 255.0) as u8;
        if out_a > 0 {
            px[0] = b;
            px[1] = g;
            px[2] = r;
            px[3] = out_a;
        }
    }
    Bgra { width: mask.width, height: mask.height, data }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(size: u32, from: u32, to: u32, alpha: u8) -> Bgra {
        let mut b = Bgra { width: size, height: size, data: vec![0; (size * size * 4) as usize] };
        for y in from..to {
            for x in from..to {
                let i = ((y * size + x) * 4) as usize;
                b.data[i..i + 4].copy_from_slice(&[255, 255, 255, alpha]);
            }
        }
        b
    }

    fn alpha(b: &Bgra, x: u32, y: u32) -> u8 {
        b.data[((y * b.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn nothing_in_nothing_out() {
        for size in [16, 48, 64] {
            let s = shadow(&square(size, 0, 0, 0));
            assert_eq!((s.width, s.height), (size, size));
            assert!(s.data.iter().all(|&b| b == 0));
        }
    }

    #[test]
    fn the_shadow_falls_below_the_icon_and_not_above_it() {
        for size in [16u32, 64] {
            let (from, to) = (size * 3 / 8, size * 5 / 8);
            let s = shadow(&square(size, from, to, 255));
            let mid = size / 2;
            assert!(alpha(&s, mid, to) > 0, "just below the bottom edge ({size} px)");
            assert!(alpha(&s, mid, to + 1) > 0);
            // the shift and the blur together reach `2 * reach - reach` above the top edge: the rows above that are clear
            let clear = from.saturating_sub(reach(size) as u32 + 1);
            for y in 0..clear {
                assert!((0..size).all(|x| alpha(&s, x, y) == 0), "row {y} of {size}");
            }
            assert!(alpha(&s, mid, mid) > alpha(&s, mid, from.saturating_sub(1)), "denser under the icon than at its top edge");
        }
    }

    #[test]
    fn the_shadow_is_black_and_never_darker_than_its_strength() {
        let s = shadow(&square(64, 8, 56, 255));
        assert!(s.data.chunks_exact(4).all(|p| p[..3] == [0, 0, 0]));
        let top = s.data.chunks_exact(4).map(|p| p[3]).max().unwrap();
        assert!(top > 0 && top as f32 <= STRENGTH * 255.0 + 1.0, "{top}");
        // a half see-through icon casts half the shadow
        let half = shadow(&square(64, 8, 56, 128)).data.chunks_exact(4).map(|p| p[3]).max().unwrap();
        assert!(half < top);
    }

    #[test]
    fn reach_grows_with_the_icon() {
        assert_eq!([reach(16), reach(24), reach(32), reach(48), reach(64), reach(137)], [1, 1, 1, 2, 2, 4]);
    }

    #[test]
    fn a_bitmap_shorter_than_it_says_gives_an_empty_shadow() {
        let s = shadow(&Bgra { width: 8, height: 8, data: vec![255; 10] });
        assert!(s.data.iter().all(|&b| b == 0));
    }

    #[test]
    fn aura_mask_hugs_l_shape_silhouette_and_tints_bgra() {
        // 48x48 L-shaped icon: vertical bar x in 6..18, horizontal bar y in 30..42; top-right quadrant empty.
        let mut icon = Bgra { width: 48, height: 48, data: vec![0; 48 * 48 * 4] };
        for y in 6..42 {
            for x in 6..42 {
                if x < 18 || y >= 30 {
                    let i = (y * 48 + x) * 4;
                    icon.data[i..i + 4].copy_from_slice(&[200, 120, 40, 255]);
                }
            }
        }
        let mask = aura_mask(&icon);
        assert!(mask.pad >= 3);
        assert_eq!(mask.width, 48 + 2 * mask.pad);
        assert_eq!(mask.height, 48 + 2 * mask.pad);
        let at = |ix: i32, iy: i32| -> u8 {
            let x = (ix + mask.pad as i32) as usize;
            let y = (iy + mask.pad as i32) as usize;
            mask.alpha[y * mask.width as usize + x]
        };
        // Just outside the left edge of the L bar: clearly glowing!
        assert!(at(4, 15) > 30, "outer left contour of L should glow: {}", at(4, 15));
        // Just inside the inner corner of the L: glowing around the concave bend!
        assert!(at(19, 28) > 30, "concave inner corner of L should glow: {}", at(19, 28));
        // Far in the empty top-right quadrant of the icon: completely transparent (proves non-circular silhouette shape!).
        assert_eq!(at(40, 8), 0, "empty quadrant must stay transparent, not a circular blob");
        // Verify BGRA byte order on tinting.
        let tinted = tint_aura(&mask, [250, 180, 30], 0.8);
        let p = ((15 + mask.pad as usize) * tinted.width as usize + (4 + mask.pad as usize)) * 4;
        assert_eq!(&tinted.data[p..p + 3], &[30, 180, 250], "straight BGRA order");
        assert!(tinted.data[p + 3] > 20);

        // Even a 100% full-bleed solid 64x64 square icon must fade strictly to 0 alpha on all 4 mask borders.
        let full = square(64, 0, 64, 255);
        let fm = aura_mask(&full);
        let (fw, fh) = (fm.width as usize, fm.height as usize);
        for x in 0..fw {
            assert_eq!(fm.alpha[x], 0, "top border clipped at x={x}");
            assert_eq!(fm.alpha[(fh - 1) * fw + x], 0, "bottom border clipped at x={x}");
        }
        for y in 0..fh {
            assert_eq!(fm.alpha[y * fw], 0, "left border clipped at y={y}");
            assert_eq!(fm.alpha[y * fw + (fw - 1)], 0, "right border clipped at y={y}");
        }
    }
}
