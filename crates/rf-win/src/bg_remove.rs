//! 100% offline, local image background remover (`*_nobg.png`).
//!
//! Uses perimeter color median estimation + edge-seeded flood fill in perceptual RGB distance
//! with smooth boundary alpha feathering so subjects keep crisp edges without jagged halos.
//! Zero internet access, zero external binaries.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use image::{GenericImageView, ImageBuffer, Rgba};

/// Supported image extensions for offline background removal.
pub fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "webp" | "bmp"))
}

/// Computes the non-overwriting output path `<stem>_nobg.png` next to `input`.
pub fn output_path_for(input: &Path) -> PathBuf {
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("imagen");
    let first = parent.join(format!("{stem}_nobg.png"));
    if !first.exists() {
        return first;
    }
    for n in 2..1000 {
        let cand = parent.join(format!("{stem}_nobg_{n}.png"));
        if !cand.exists() {
            return cand;
        }
    }
    first
}

fn color_dist_sq(a: [u8; 3], b: [u8; 3]) -> u32 {
    let dr = i32::from(a[0]) - i32::from(b[0]);
    let dg = i32::from(a[1]) - i32::from(b[1]);
    let db = i32::from(a[2]) - i32::from(b[2]);
    // Perceptual RGB weighting (redmean approximation)
    let r_mean = (i32::from(a[0]) + i32::from(b[0])) / 2;
    let wr = 512 + r_mean;
    let wg = 1024;
    let wb = 767 - r_mean;
    (((wr * dr * dr) >> 8) + ((wg * dg * dg) >> 8) + ((wb * db * db) >> 8)) as u32
}

fn estimate_border_bg(img: &ImageBuffer<Rgba<u8>, Vec<u8>>) -> [u8; 3] {
    let (w, h) = img.dimensions();
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();
    let step_x = (w / 64).max(1);
    let step_y = (h / 64).max(1);
    let mut sample = |x: u32, y: u32| {
        let p = img.get_pixel(x, y).0;
        if p[3] > 200 {
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
    };
    for x in (0..w).step_by(step_x as usize) {
        sample(x, 0);
        sample(x, h - 1);
    }
    for y in (0..h).step_by(step_y as usize) {
        sample(0, y);
        sample(w - 1, y);
    }
    if rs.is_empty() {
        return [255, 255, 255];
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    [rs[mid], gs[mid], bs[mid]]
}

const HARD_THRESH_SQ: u32 = 38 * 38 * 4;
const SOFT_THRESH_SQ: u32 = 64 * 64 * 4;
const LOCAL_STEP_SQ: u32 = 26 * 26 * 4;

fn flood_fill_background(rgba: &ImageBuffer<Rgba<u8>, Vec<u8>>, bg: [u8; 3]) -> anyhow::Result<Vec<u8>> {
    let (w, h) = rgba.dimensions();
    let total = (w as usize).checked_mul(h as usize).ok_or_else(|| anyhow::anyhow!("Imagen demasiado grande"))?;
    let mut bg_mask = vec![0u8; total];
    let mut queue = VecDeque::with_capacity((w + h) as usize * 2);

    let mut try_seed = |x: u32, y: u32| {
        let idx = (y as usize) * (w as usize) + (x as usize);
        if bg_mask[idx] != 0 {
            return;
        }
        let p = rgba.get_pixel(x, y).0;
        if p[3] < 16 || color_dist_sq([p[0], p[1], p[2]], bg) <= HARD_THRESH_SQ {
            bg_mask[idx] = 2;
            queue.push_back((x, y));
        }
    };
    for x in 0..w {
        try_seed(x, 0);
        try_seed(x, h - 1);
    }
    for y in 0..h {
        try_seed(0, y);
        try_seed(w - 1, y);
    }

    while let Some((cx, cy)) = queue.pop_front() {
        let cp = rgba.get_pixel(cx, cy).0;
        let c_rgb = [cp[0], cp[1], cp[2]];
        let neighbors = [
            cx.checked_sub(1).map(|nx| (nx, cy)),
            (cx + 1 < w).then_some((cx + 1, cy)),
            cy.checked_sub(1).map(|ny| (cx, ny)),
            (cy + 1 < h).then_some((cx, cy + 1)),
        ];
        for (nx, ny) in neighbors.into_iter().flatten() {
            let nidx = (ny as usize) * (w as usize) + (nx as usize);
            if bg_mask[nidx] != 0 {
                continue;
            }
            let np = rgba.get_pixel(nx, ny).0;
            let n_rgb = [np[0], np[1], np[2]];
            let d_bg = color_dist_sq(n_rgb, bg);
            let d_local = color_dist_sq(n_rgb, c_rgb);
            if np[3] < 16 || d_bg <= HARD_THRESH_SQ || (d_bg <= SOFT_THRESH_SQ && d_local <= LOCAL_STEP_SQ) {
                bg_mask[nidx] = 2;
                queue.push_back((nx, ny));
            } else if d_bg <= SOFT_THRESH_SQ {
                bg_mask[nidx] = 1;
            }
        }
    }
    Ok(bg_mask)
}

/// Removes the dominant border-connected background from `input` offline and writes a transparent PNG.
/// Returns the created output path.
pub fn remove_background_offline(input: &Path) -> anyhow::Result<PathBuf> {
    let dyn_img = image::open(input)?;
    let (w, h) = dyn_img.dimensions();
    anyhow::ensure!(w > 0 && h > 0, "Imagen vacía");
    let mut rgba = dyn_img.to_rgba8();
    let bg = estimate_border_bg(&rgba);
    let bg_mask = flood_fill_background(&rgba, bg)?;

    for y in 0..h {
        for x in 0..w {
            let idx = (y as usize) * (w as usize) + (x as usize);
            let px = rgba.get_pixel_mut(x, y);
            match bg_mask[idx] {
                2 => px.0[3] = 0,
                1 => {
                    let d = color_dist_sq([px.0[0], px.0[1], px.0[2]], bg);
                    let ratio = ((d.saturating_sub(HARD_THRESH_SQ)) as f32 / (SOFT_THRESH_SQ - HARD_THRESH_SQ) as f32).clamp(0.0, 1.0);
                    px.0[3] = (f32::from(px.0[3]) * ratio).round() as u8;
                }
                _ => {}
            }
        }
    }

    let out = output_path_for(input);
    rgba.save(&out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_uniform_border_background_and_preserves_subject() {
        let dir = std::env::temp_dir().join(format!("rf-bgremove-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("sample.png");
        let mut img = ImageBuffer::from_pixel(32, 32, Rgba([245u8, 245, 245, 255]));
        for y in 10..22 {
            for x in 10..22 {
                img.put_pixel(x, y, Rgba([20u8, 90, 210, 255]));
            }
        }
        img.save(&src).unwrap();
        let out = remove_background_offline(&src).unwrap();
        assert!(out.exists());
        let res = image::open(&out).unwrap().to_rgba8();
        assert_eq!(res.get_pixel(0, 0).0[3], 0, "corner background must become transparent");
        assert_eq!(res.get_pixel(16, 16).0[3], 255, "center subject must remain opaque");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
