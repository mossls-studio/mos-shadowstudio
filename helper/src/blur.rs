// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 MOSSLS

//! Pure-Rust fast separable Gaussian approximation (3-pass box blur) with
//! zero-border semantics, ROI cropping, exact-centroid downsampling, and
//! parallel row execution via `std::thread::scope`.

use std::thread;

/// A downsampled (or full-res, when `step == 1`) single-channel planar matte
/// anchored at integer ROI origin `(x0, y0)` in full-buffer coordinates.
#[derive(Clone, Debug)]
pub struct BlurPlane {
    pub data: Vec<f32>,
    pub w: usize,
    pub h: usize,
    pub x0: usize,
    pub y0: usize,
    pub step: usize,
}

impl BlurPlane {
    /// Sample at continuous full-buffer coordinate `(sx, sy)` with bilinear
    /// interpolation and strict zero-border semantics outside the plane.
    #[inline]
    pub fn sample_zero(&self, sx: f32, sy: f32) -> f32 {
        if self.w == 0 || self.h == 0 {
            return 0.0;
        }
        let k = self.step as f32;
        let half = (self.step.saturating_sub(1)) as f32 * 0.5;
        let fx = (sx - self.x0 as f32 - half) / k;
        let fy = (sy - self.y0 as f32 - half) / k;

        if !fx.is_finite() || !fy.is_finite() {
            return 0.0;
        }
        let wf = self.w as f32;
        let hf = self.h as f32;
        if fx <= -1.0 || fx >= wf || fy <= -1.0 || fy >= hf {
            return 0.0;
        }

        let ix0 = fx.floor() as isize;
        let iy0 = fy.floor() as isize;
        let wx = fx - ix0 as f32;
        let wy = fy - iy0 as f32;
        let wx0 = 1.0 - wx;
        let wy0 = 1.0 - wy;

        let wi = self.w as isize;
        let hi = self.h as isize;

        let get = |ix: isize, iy: isize| -> f32 {
            if ix < 0 || ix >= wi || iy < 0 || iy >= hi {
                0.0
            } else {
                self.data[iy as usize * self.w + ix as usize]
            }
        };

        let a00 = get(ix0, iy0);
        let a10 = get(ix0 + 1, iy0);
        let a01 = get(ix0, iy0 + 1);
        let a11 = get(ix0 + 1, iy0 + 1);

        let top = a00 * wx0 + a10 * wx;
        let bot = a01 * wx0 + a11 * wx;
        top * wy0 + bot * wy
    }
}

/// Compute optimal odd box-blur kernel widths for `n` passes approximating a
/// Gaussian with standard deviation `sigma`.
fn boxes_for_gauss(sigma: f32, n: usize) -> Vec<usize> {
    if sigma <= 0.0 || n == 0 {
        return vec![1; n];
    }
    let w_ideal = (12.0 * sigma * sigma / n as f32 + 1.0).sqrt();
    let mut wl = w_ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wl = wl.max(1);
    let wu = wl + 2;
    let m_ideal = (12.0 * sigma * sigma
        - (n as f32) * (wl * wl) as f32
        - 4.0 * (n as f32) * wl as f32
        - 3.0 * (n as f32))
        / (-4.0 * wl as f32 - 4.0);
    let m = m_ideal.round().max(0.0) as usize;
    (0..n)
        .map(|i| if i < m { wl as usize } else { wu as usize })
        .collect()
}

/// 1D box blur row pass with strict zero-border semantics outside `[0, w)`.
fn row_box_zero(s: &[f32], d: &mut [f32], w: usize, r: usize) {
    if w == 0 {
        return;
    }
    if r == 0 {
        d[..w].copy_from_slice(&s[..w]);
        return;
    }
    let k = 1.0 / (2 * r + 1) as f32;
    let mut sum = 0.0f32;
    let init_end = r.min(w - 1);
    for &v in &s[..=init_end] {
        sum += v;
    }
    for x in 0..w {
        d[x] = sum * k;
        let add_idx = x + r + 1;
        if add_idx < w {
            sum += s[add_idx];
        }
        if x >= r {
            let sub_idx = x - r;
            if sub_idx < w {
                sum -= s[sub_idx];
            }
        }
    }
}

pub fn threads_for(h: usize) -> usize {
    let n = thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    n.min(h.max(1)).max(1)
}

fn box_rows_zero(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize) {
    if w == 0 || h == 0 {
        return;
    }
    if r == 0 {
        dst[..w * h].copy_from_slice(&src[..w * h]);
        return;
    }
    let threads = threads_for(h);
    if threads <= 1 || h < 96 {
        for y in 0..h {
            row_box_zero(
                &src[y * w..(y + 1) * w],
                &mut dst[y * w..(y + 1) * w],
                w,
                r,
            );
        }
        return;
    }
    let chunk = h.div_ceil(threads);
    thread::scope(|scope| {
        for (ci, out) in dst.chunks_mut(chunk * w).enumerate() {
            let start = ci * chunk;
            scope.spawn(move || {
                for (yi, row) in out.chunks_mut(w).enumerate() {
                    let y = start + yi;
                    row_box_zero(&src[y * w..(y + 1) * w], row, w, r);
                }
            });
        }
    });
}

fn transpose(src: &[f32], dst: &mut [f32], w: usize, h: usize) {
    const BLOCK: usize = 32;
    let mut y0 = 0;
    while y0 < h {
        let y1 = (y0 + BLOCK).min(h);
        let mut x0 = 0;
        while x0 < w {
            let x1 = (x0 + BLOCK).min(w);
            for y in y0..y1 {
                let row = &src[y * w..y * w + w];
                for x in x0..x1 {
                    dst[x * h + y] = row[x];
                }
            }
            x0 = x1;
        }
        y0 = y1;
    }
}

/// Perform separable multi-pass zero-border box blur on a contiguous `w x h` plane.
pub fn blur_plane_zero_inplace(buf: &mut [f32], w: usize, h: usize, sigma: f32, passes: usize) {
    let n = w * h;
    if n == 0 || sigma <= 0.05 || buf.len() < n {
        return;
    }
    let widths = boxes_for_gauss(sigma, passes);
    if widths.iter().all(|&ww| ww <= 1) {
        return;
    }
    let mut a = buf[..n].to_vec();
    let mut b = vec![0.0f32; n];

    for &width in &widths {
        let r = width.saturating_sub(1) / 2;
        box_rows_zero(&a, &mut b, w, h, r);
        std::mem::swap(&mut a, &mut b);
    }
    transpose(&a, &mut b, w, h);
    std::mem::swap(&mut a, &mut b);

    for &width in &widths {
        let r = width.saturating_sub(1) / 2;
        box_rows_zero(&a, &mut b, h, w, r);
        std::mem::swap(&mut a, &mut b);
    }
    transpose(&a, &mut b, h, w);
    buf[..n].copy_from_slice(&b);
}

/// Extract and blur a single-channel alpha ROI `(ax0, ay0, ax1, ay1)` from a
/// `full_w x full_h` plane with Gaussian standard deviation `sigma`, using
/// zero-border semantics and automatic exact-centroid downsampling for large sigmas.
pub fn blur_alpha_roi(
    src: &[f32],
    full_w: usize,
    full_h: usize,
    alpha_roi: (usize, usize, usize, usize),
    sigma: f32,
) -> BlurPlane {
    let (ax0, ay0, ax1, ay1) = alpha_roi;
    if full_w == 0 || full_h == 0 || ax1 <= ax0 || ay1 <= ay0 {
        return BlurPlane {
            data: Vec::new(),
            w: 0,
            h: 0,
            x0: 0,
            y0: 0,
            step: 1,
        };
    }

    let sigma = if sigma.is_finite() && sigma > 0.05 {
        sigma
    } else {
        0.0
    };

    // Expand ROI to capture the Gaussian tail (zero outside buffer).
    let margin = if sigma > 0.0 {
        (sigma * 3.0).ceil() as usize + 2
    } else {
        0
    };
    let rx0 = ax0.saturating_sub(margin);
    let ry0 = ay0.saturating_sub(margin);
    let rx1 = (ax1 + margin).min(full_w);
    let ry1 = (ay1 + margin).min(full_h);
    let rw = rx1 - rx0;
    let rh = ry1 - ry0;

    // Choose exact-centroid downsampling step for large sigmas.
    let step = if sigma >= 4.0 {
        ((sigma / 2.2) as usize).clamp(2, 6).min(rw).min(rh).max(1)
    } else {
        1
    };

    let dw = rw.div_ceil(step);
    let dh = rh.div_ceil(step);
    let mut data = vec![0.0f32; dw * dh];

    if step == 1 {
        for y in 0..dh {
            let sy = ry0 + y;
            let src_row = &src[sy * full_w + rx0..sy * full_w + rx1];
            data[y * dw..(y + 1) * dw].copy_from_slice(src_row);
        }
    } else {
        let inv_area = 1.0 / (step * step) as f32;
        let threads = threads_for(dh);
        let chunk = dh.div_ceil(threads);
        thread::scope(|scope| {
            for (ci, out_rows) in data.chunks_mut(chunk * dw).enumerate() {
                let start = ci * chunk;
                scope.spawn(move || {
                    let rows = out_rows.len() / dw;
                    for ri in 0..rows {
                        let dy = start + ri;
                        let sy0 = ry0 + dy * step;
                        let sy1 = (sy0 + step).min(ry1);
                        let row_out = &mut out_rows[ri * dw..(ri + 1) * dw];
                        for dx in 0..dw {
                            let sx0 = rx0 + dx * step;
                            let sx1 = (sx0 + step).min(rx1);
                            let mut acc = 0.0f32;
                            for sy in sy0..sy1 {
                                let base = sy * full_w;
                                for sx in sx0..sx1 {
                                    acc += src[base + sx];
                                }
                            }
                            row_out[dx] = acc * inv_area;
                        }
                    }
                });
            }
        });
    }

    if sigma > 0.05 {
        let eff_sigma = sigma / step as f32;
        blur_plane_zero_inplace(&mut data, dw, dh, eff_sigma, 3);
    }

    BlurPlane {
        data,
        w: dw,
        h: dh,
        x0: rx0,
        y0: ry0,
        step,
    }
}

/// Blur 4 premultiplied planar shadow channels `(r, g, b, a)` of size `rw x rh`
/// in place in parallel with exact-centroid downsampling when `sigma >= 4.0`.
#[allow(clippy::too_many_arguments)]
pub fn blur_rgba_planar_roi(
    r: &mut [f32],
    g: &mut [f32],
    b: &mut [f32],
    a: &mut [f32],
    rw: usize,
    rh: usize,
    sigma: f32,
) {
    if rw == 0 || rh == 0 || !sigma.is_finite() || sigma <= 0.05 {
        return;
    }
    let step = if sigma >= 4.0 {
        ((sigma / 2.2) as usize).clamp(2, 6).min(rw).min(rh).max(1)
    } else {
        1
    };

    if step == 1 {
        thread::scope(|scope| {
            scope.spawn(|| blur_plane_zero_inplace(r, rw, rh, sigma, 3));
            scope.spawn(|| blur_plane_zero_inplace(g, rw, rh, sigma, 3));
            scope.spawn(|| blur_plane_zero_inplace(b, rw, rh, sigma, 3));
            scope.spawn(|| blur_plane_zero_inplace(a, rw, rh, sigma, 3));
        });
        return;
    }

    let eff_sigma = sigma / step as f32;
    let dw = rw.div_ceil(step);
    let dh = rh.div_ceil(step);

    let blur_one = |plane: &mut [f32]| {
        let mut ds = downsample_zero(plane, rw, rh, dw, dh, step);
        blur_plane_zero_inplace(&mut ds, dw, dh, eff_sigma, 3);
        let bp = BlurPlane {
            data: ds,
            w: dw,
            h: dh,
            x0: 0,
            y0: 0,
            step,
        };
        for y in 0..rh {
            let fy = y as f32;
            let row = &mut plane[y * rw..(y + 1) * rw];
            for x in 0..rw {
                row[x] = bp.sample_zero(x as f32, fy);
            }
        }
    };

    thread::scope(|scope| {
        scope.spawn(|| blur_one(r));
        scope.spawn(|| blur_one(g));
        scope.spawn(|| blur_one(b));
        scope.spawn(|| blur_one(a));
    });
}

fn downsample_zero(src: &[f32], rw: usize, rh: usize, dw: usize, dh: usize, step: usize) -> Vec<f32> {
    let mut dst = vec![0.0f32; dw * dh];
    let inv_area = 1.0 / (step * step) as f32;
    for dy in 0..dh {
        let sy0 = dy * step;
        let sy1 = (sy0 + step).min(rh);
        for dx in 0..dw {
            let sx0 = dx * step;
            let sx1 = (sx0 + step).min(rw);
            let mut acc = 0.0f32;
            for sy in sy0..sy1 {
                let base = sy * rw;
                for sx in sx0..sx1 {
                    acc += src[base + sx];
                }
            }
            dst[dy * dw + dx] = acc * inv_area;
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsampled_blur_preserves_centroid() {
        let w = 128;
        let h = 128;
        let mut src = vec![0.0f32; w * h];
        // Asymmetrical rectangle centered at (53.5, 71.5)
        for y in 66..78 {
            for x in 48..60 {
                src[y * w + x] = 1.0;
            }
        }
        let bp = blur_alpha_roi(&src, w, h, (48, 66, 60, 78), 10.0);
        assert!(bp.step >= 2);
        let mut sum = 0.0f64;
        let mut cx = 0.0f64;
        let mut cy = 0.0f64;
        for y in 0..h {
            for x in 0..w {
                let v = bp.sample_zero(x as f32, y as f32) as f64;
                sum += v;
                cx += v * x as f64;
                cy += v * y as f64;
            }
        }
        assert!(sum > 100.0);
        let ex = cx / sum;
        let ey = cy / sum;
        assert!((ex - 53.5).abs() < 0.15, "centroid x drifted: {ex}");
        assert!((ey - 71.5).abs() < 0.15, "centroid y drifted: {ey}");
    }

    #[test]
    fn zero_border_drops_off_outside() {
        let w = 32;
        let h = 32;
        let mut src = vec![1.0f32; w * h];
        blur_plane_zero_inplace(&mut src, w, h, 3.0, 3);
        let edge = src[0];
        let center = src[16 * w + 16];
        assert!(center > 0.99);
        assert!(edge < 0.35, "expected zero-border edge attenuation, got {edge}");
    }

    #[test]
    fn energy_conserved_in_interior() {
        let w = 64;
        let h = 64;
        let mut src = vec![0.0f32; w * h];
        src[32 * w + 32] = 1.0;
        blur_plane_zero_inplace(&mut src, w, h, 3.0, 3);
        let sum: f32 = src.iter().sum();
        assert!((sum - 1.0).abs() < 1e-3, "energy not conserved: {sum}");
    }
}
