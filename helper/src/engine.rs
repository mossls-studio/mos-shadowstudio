// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 MOSSLS

//! Pure-Rust multi-layer shadow rendering engine for `mos_多层阴影` / `mos_shadowstudio`.
//!
//! Decoupled from EffectCraft's Helper Protocol and JSON/i18n layers so it can be
//! migrated directly to `storytold/craft-extensions` or WASM hosts.
//!
//! Angle convention (matches After Effects `Drop Shadow` Direction):
//! - `0°`: shadow projects straight UP `(0, -1)`
//! - `90°`: shadow projects RIGHT `(+1, 0)`
//! - `135°` (default): shadow projects BOTTOM-RIGHT `(+0.707, +0.707)`
//! - `180°`: shadow projects DOWN `(0, +1)`
//! - `270°`: shadow projects LEFT `(-1, 0)`
//!
//! Formula: `dir = (angle.to_radians().sin(), -angle.to_radians().cos())`.
//! In `Inner Shadow` mode, the same `(dx, dy)` shifts the occluding alpha mask,
//! placing the inner shadow along the rim facing the light source (consistent
//! with the external drop shadow cast opposite the light).

use crate::blur::{self, BlurPlane};
use std::thread;

/// Shadow projection mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShadowMode {
    /// Multi-layer exponentially distributed soft drop shadow (contact AO + ambient tail).
    Normal,
    /// Multi-layer inverted-alpha shadow clipped strictly inside the source silhouette.
    Inner,
    /// Perspective-scaled shadow layers projecting radially away from `origin_point`.
    Radial,
    /// Smooth continuous directional sweep with distance-based alpha fade and color gradient.
    Long,
}

/// Typed rendering parameters in canonical engine units.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub mode: ShadowMode,
    /// Cast direction in degrees (AE Drop Shadow Direction: 0=up, 90=right, 135=down-right).
    pub angle: f32,
    /// Projection distance in layer pixels (scaled by `frame.scale` at render time).
    pub distance: f32,
    /// Maximum blur softness radius in layer pixels (scaled by `frame.scale` at render time).
    pub softness: f32,
    /// Overall shadow opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Number of stacked shadow layers in `[2, 8]`.
    pub layers: u32,
    /// Exponential distance/opacity falloff strength in `[0.0, 1.0]`.
    pub falloff: f32,
    /// Matte choke/expand amount in `[-1.0, 1.0]`.
    pub spread: f32,
    /// Contact/near shadow straight RGBA color.
    pub color_near: [f32; 4],
    /// Tail/far shadow straight RGBA color.
    pub color_far: [f32; 4],
    /// Radial projection center in **buffer pixels**.
    pub origin_point: [f32; 2],
    /// When true, output only the shadow layer (preserving premultiplied alpha).
    pub shadow_only: bool,
    /// Dry/wet mix in `[0.0, 1.0]`. `0.0` is a bit-exact identity.
    pub mix: f32,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            mode: ShadowMode::Normal,
            angle: 135.0,
            distance: 48.0,
            softness: 40.0,
            opacity: 0.65,
            layers: 5,
            falloff: 0.55,
            spread: 0.0,
            color_near: [0.02, 0.03, 0.06, 1.0],
            color_far: [0.08, 0.14, 0.28, 1.0],
            origin_point: [0.0, 0.0],
            shadow_only: false,
            mix: 1.0,
        }
    }
}

#[inline]
fn sanitize_f(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

#[inline]
fn sanitize_scale(scale: f64) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale as f32
    } else {
        1.0
    }
}

#[inline]
fn sanitize_color(c: [f32; 4]) -> [f32; 4] {
    [
        sanitize_f(c[0]).max(0.0),
        sanitize_f(c[1]).max(0.0),
        sanitize_f(c[2]).max(0.0),
        sanitize_f(c[3]).clamp(0.0, 1.0),
    ]
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn lerp_color(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        lerp(a[0], b[0], t),
        lerp(a[1], b[1], t),
        lerp(a[2], b[2], t),
        lerp(a[3], b[3], t),
    ]
}

#[inline]
fn direction_from_angle(angle_deg: f32) -> (f32, f32) {
    let rad = sanitize_f(angle_deg).to_radians();
    (rad.sin(), -rad.cos())
}

#[inline]
fn apply_spread(m: f32, spread: f32) -> f32 {
    let m = m.clamp(0.0, 1.0);
    if spread > 0.001 {
        let hi = (1.0 - spread * 0.85).max(0.05);
        (m / hi).clamp(0.0, 1.0)
    } else if spread < -0.001 {
        let lo = (-spread * 0.85).min(0.95);
        ((m - lo) / (1.0 - lo)).clamp(0.0, 1.0)
    } else {
        m
    }
}

/// Compute required transparent canvas padding (in buffer pixels per side).
///
/// Returns `0` for `Inner` shadow, `mix == 0`, `opacity == 0`, or zero reach.
/// Caps at `512 px` at `scale = 1.0` (scaled proportionally with `scale`, hard-capped at `4096`).
pub fn padding(params: &Params, scale: f64) -> u32 {
    if params.mode == ShadowMode::Inner {
        return 0;
    }
    let mix = sanitize_f(params.mix).clamp(0.0, 1.0);
    let opacity = sanitize_f(params.opacity).clamp(0.0, 1.0);
    if mix <= 0.0 || opacity <= 0.0 {
        return 0;
    }
    let s = sanitize_scale(scale);
    let dist = sanitize_f(params.distance).max(0.0) * s;
    let soft = sanitize_f(params.softness).max(0.0) * s;
    let sp = sanitize_f(params.spread).clamp(-1.0, 1.0);
    let spread_pad = if sp > 0.0 {
        sp * (soft * 0.5 + 9.0 * s)
    } else {
        0.0
    };
    let reach = dist + soft * 1.6 + spread_pad;
    if !reach.is_finite() || reach <= 0.0 {
        return 0;
    }
    let max_pad = (512.0 * s).ceil().clamp(0.0, 4096.0) as u32;
    (reach.ceil() as u32).min(max_pad)
}

#[derive(Clone, Copy)]
struct LayerSpec {
    d_frac: f32,
    sigma: f32,
    weight: f32,
    color: [f32; 4],
}

fn build_layer_specs(
    layers: u32,
    falloff: f32,
    soft_px: f32,
    spread: f32,
    scale: f32,
    color_near: [f32; 4],
    color_far: [f32; 4],
) -> Vec<LayerSpec> {
    let n = layers.clamp(2, 8) as usize;
    let f = falloff.clamp(0.0, 1.0);
    let dist_exp = 1.0 + f * 2.2;
    let soft_exp = 1.0 + f * 1.6;
    let sigma_max = (soft_px * 0.5).max(0.0);
    let min_spread_sigma = if spread.abs() > 0.001 {
        spread.abs() * 3.0 * scale
    } else {
        0.0
    };
    let decay = f * 2.4;

    let mut specs = Vec::with_capacity(n);
    let mut w_sum = 0.0f32;
    for k in 0..n {
        let t = (k as f32 + 1.0) / n as f32;
        let t_norm = k as f32 / (n - 1) as f32;
        let d_frac = t.powf(dist_exp);
        let sigma = (sigma_max * t.powf(soft_exp)).max(min_spread_sigma);
        let weight = (-decay * t_norm).exp();
        w_sum += weight;
        specs.push(LayerSpec {
            d_frac,
            sigma,
            weight,
            color: lerp_color(color_near, color_far, t_norm),
        });
    }
    let inv_w = if w_sum > 1e-6 { 1.0 / w_sum } else { 1.0 / n as f32 };
    for spec in &mut specs {
        spec.weight *= inv_w;
    }
    specs
}

fn find_alpha_roi(alpha: &[f32], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;
    for y in 0..h {
        let row = &alpha[y * w..(y + 1) * w];
        for (x, &a) in row.iter().enumerate() {
            if a > 1e-5 {
                found = true;
                if x < min_x {
                    min_x = x;
                }
                if x >= max_x {
                    max_x = x + 1;
                }
                if y < min_y {
                    min_y = y;
                }
                if y >= max_y {
                    max_y = y + 1;
                }
            }
        }
    }
    if found {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

/// Prepare unique `BlurPlane`s for the requested layers, deduplicating nearly identical sigmas.
fn build_blur_planes(
    alpha: &[f32],
    w: usize,
    h: usize,
    roi: (usize, usize, usize, usize),
    specs: &[LayerSpec],
) -> (Vec<BlurPlane>, Vec<usize>) {
    let mut planes: Vec<BlurPlane> = Vec::with_capacity(specs.len());
    let mut sigmas: Vec<f32> = Vec::with_capacity(specs.len());
    let mut plane_ids = Vec::with_capacity(specs.len());

    for spec in specs {
        if let Some(pos) = sigmas
            .iter()
            .position(|&s| (s - spec.sigma).abs() <= 0.05)
        {
            plane_ids.push(pos);
        } else {
            let bp = blur::blur_alpha_roi(alpha, w, h, roi, spec.sigma);
            plane_ids.push(planes.len());
            planes.push(bp);
            sigmas.push(spec.sigma);
        }
    }
    (planes, plane_ids)
}

#[inline]
fn write_pixel(
    px: &mut [f32],
    idx: usize,
    orig_r: f32,
    orig_g: f32,
    orig_b: f32,
    orig_a: f32,
    out_r: f32,
    out_g: f32,
    out_b: f32,
    out_a: f32,
    mix: f32,
) {
    let r = sanitize_f(orig_r + (out_r - orig_r) * mix);
    let g = sanitize_f(orig_g + (out_g - orig_g) * mix);
    let b = sanitize_f(orig_b + (out_b - orig_b) * mix);
    let a = sanitize_f(orig_a + (out_a - orig_a) * mix).clamp(0.0, 1.0);
    px[idx] = r;
    px[idx + 1] = g;
    px[idx + 2] = b;
    px[idx + 3] = a;
}

/// Apply `mos_shadowstudio` in place on a premultiplied RGBA `f32` buffer.
pub fn render(
    px: &mut [f32],
    w: usize,
    h: usize,
    scale: f64,
    params: &Params,
) -> Result<(), String> {
    let expected = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "frame dimensions overflow".to_string())?;
    if w == 0 || h == 0 || px.len() < expected {
        return Ok(());
    }

    let mix = sanitize_f(params.mix).clamp(0.0, 1.0);
    if mix <= 0.0 {
        // Guaranteed bit-exact identity at mix == 0.
        return Ok(());
    }

    let opacity = sanitize_f(params.opacity).clamp(0.0, 1.0);
    if opacity <= 0.0 {
        if !params.shadow_only {
            return Ok(());
        }
        // Shadow only with 0% opacity blends toward transparent.
        let keep = 1.0 - mix;
        for chunk in px[..expected].chunks_exact_mut(4) {
            chunk[0] = sanitize_f(chunk[0]) * keep;
            chunk[1] = sanitize_f(chunk[1]) * keep;
            chunk[2] = sanitize_f(chunk[2]) * keep;
            chunk[3] = (sanitize_f(chunk[3]).clamp(0.0, 1.0) * keep).clamp(0.0, 1.0);
        }
        return Ok(());
    }

    let s = sanitize_scale(scale);
    let dist_px = sanitize_f(params.distance).max(0.0) * s;
    let soft_px = sanitize_f(params.softness).max(0.0) * s;
    let falloff = sanitize_f(params.falloff).clamp(0.0, 1.0);
    let spread = sanitize_f(params.spread).clamp(-1.0, 1.0);
    let color_near = sanitize_color(params.color_near);
    let color_far = sanitize_color(params.color_far);
    let shadow_only = params.shadow_only;

    // Extract sanitized alpha channel (clamped to [0, 1]).
    let mut alpha = vec![0.0f32; w * h];
    for (i, dst) in alpha.iter_mut().enumerate() {
        *dst = sanitize_f(px[i * 4 + 3]).clamp(0.0, 1.0);
    }

    let Some(roi) = find_alpha_roi(&alpha, w, h) else {
        // Empty transparent frame: sanitize nothing needed except leave intact.
        return Ok(());
    };

    match params.mode {
        ShadowMode::Normal => {
            let (dx, dy) = direction_from_angle(params.angle);
            let specs = build_layer_specs(
                params.layers,
                falloff,
                soft_px,
                spread,
                s,
                color_near,
                color_far,
            );
            let (planes, plane_ids) = build_blur_planes(&alpha, w, h, roi, &specs);
            let offsets: Vec<(f32, f32)> = specs
                .iter()
                .map(|sp| (dx * dist_px * sp.d_frac, dy * dist_px * sp.d_frac))
                .collect();
            render_multilayer_drop(
                px,
                w,
                h,
                &planes,
                &plane_ids,
                &specs,
                &offsets,
                opacity,
                spread,
                shadow_only,
                mix,
            );
        }
        ShadowMode::Inner => {
            let (dx, dy) = direction_from_angle(params.angle);
            let specs = build_layer_specs(
                params.layers,
                falloff,
                soft_px,
                spread,
                s,
                color_near,
                color_far,
            );
            let (planes, plane_ids) = build_blur_planes(&alpha, w, h, roi, &specs);
            let offsets: Vec<(f32, f32)> = specs
                .iter()
                .map(|sp| (dx * dist_px * sp.d_frac, dy * dist_px * sp.d_frac))
                .collect();
            render_multilayer_inner(
                px,
                w,
                h,
                roi,
                &planes,
                &plane_ids,
                &specs,
                &offsets,
                opacity,
                spread,
                shadow_only,
                mix,
            );
        }
        ShadowMode::Radial => {
            let cx = if params.origin_point[0].is_finite() {
                params.origin_point[0]
            } else {
                w as f32 * 0.5
            };
            let cy = if params.origin_point[1].is_finite() {
                params.origin_point[1]
            } else {
                h as f32 * 0.5
            };
            let r_max = max_corner_dist(roi, cx, cy).max(1.0 * s);
            let max_scale = 1.0 + (dist_px / r_max).min(16.0);
            let specs = build_layer_specs(
                params.layers,
                falloff,
                soft_px,
                spread,
                s,
                color_near,
                color_far,
            );
            let (planes, plane_ids) = build_blur_planes(&alpha, w, h, roi, &specs);
            let inv_scales: Vec<f32> = specs
                .iter()
                .map(|sp| 1.0 / (1.0 + (max_scale - 1.0) * sp.d_frac).max(1e-4))
                .collect();
            render_multilayer_radial(
                px,
                w,
                h,
                &planes,
                &plane_ids,
                &specs,
                &inv_scales,
                cx,
                cy,
                opacity,
                spread,
                shadow_only,
                mix,
            );
        }
        ShadowMode::Long => {
            let (dx, dy) = direction_from_angle(params.angle);
            render_long_shadow(
                px,
                w,
                h,
                &alpha,
                roi,
                dx,
                dy,
                dist_px,
                soft_px,
                falloff,
                spread,
                s,
                opacity,
                color_near,
                color_far,
                shadow_only,
                mix,
            );
        }
    }

    Ok(())
}

fn max_corner_dist(roi: (usize, usize, usize, usize), cx: f32, cy: f32) -> f32 {
    let (x0, y0, x1, y1) = roi;
    let xs = [x0 as f32, (x1.saturating_sub(1)) as f32];
    let ys = [y0 as f32, (y1.saturating_sub(1)) as f32];
    let mut best = 0.0f32;
    for &x in &xs {
        for &y in &ys {
            let d = ((x - cx) * (x - cx) + (y - cy) * (y - cy)).sqrt();
            if d > best {
                best = d;
            }
        }
    }
    best
}

/// Accumulate front-to-back shadow density and near->far color ramp.
///
/// Returns premultiplied `(sh_r, sh_g, sh_b, sh_a)` ready for compositing.
#[inline]
fn accumulate_sample<F>(
    specs: &[LayerSpec],
    opacity: f32,
    spread: f32,
    sample_fn: F,
) -> (f32, f32, f32, f32)
where
    F: Fn(usize) -> f32,
{
    let mut density = 0.0f32;
    let mut rem = 1.0f32;
    let mut col_r = 0.0f32;
    let mut col_g = 0.0f32;
    let mut col_b = 0.0f32;
    let mut col_a = 0.0f32;

    for (k, spec) in specs.iter().enumerate() {
        let mk = apply_spread(sample_fn(k), spread);
        if mk <= 1e-6 {
            continue;
        }
        density += mk * spec.weight;
        if rem > 1e-5 {
            let take = rem * mk;
            col_r += spec.color[0] * take;
            col_g += spec.color[1] * take;
            col_b += spec.color[2] * take;
            col_a += spec.color[3] * take;
            rem *= 1.0 - mk;
        }
    }

    if density <= 1e-6 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let cov = 1.0 - rem;
    if cov <= 1e-6 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let inv_cov = 1.0 / cov;
    let sr = col_r * inv_cov;
    let sg = col_g * inv_cov;
    let sb = col_b * inv_cov;
    let sa_col = (col_a * inv_cov).clamp(0.0, 1.0);

    let sh_a = (density * opacity * sa_col).clamp(0.0, 1.0);
    (sr * sh_a, sg * sh_a, sb * sh_a, sh_a)
}

#[allow(clippy::too_many_arguments)]
fn render_multilayer_drop(
    px: &mut [f32],
    w: usize,
    h: usize,
    planes: &[BlurPlane],
    plane_ids: &[usize],
    specs: &[LayerSpec],
    offsets: &[(f32, f32)],
    opacity: f32,
    spread: f32,
    shadow_only: bool,
    mix: f32,
) {
    let row_stride = w * 4;
    let threads = blur::threads_for(h);
    let chunk = h.div_ceil(threads);
    let expected = h * row_stride;

    thread::scope(|scope| {
        for (ci, slice) in px[..expected].chunks_mut(chunk * row_stride).enumerate() {
            let y_start = ci * chunk;
            scope.spawn(move || {
                let rows = slice.len() / row_stride;
                for ri in 0..rows {
                    let y = y_start + ri;
                    let yf = y as f32;
                    let base = ri * row_stride;
                    for x in 0..w {
                        let i = base + x * 4;
                        let orig_r = sanitize_f(slice[i]);
                        let orig_g = sanitize_f(slice[i + 1]);
                        let orig_b = sanitize_f(slice[i + 2]);
                        let orig_a = sanitize_f(slice[i + 3]).clamp(0.0, 1.0);
                        let xf = x as f32;

                        let (sh_r, sh_g, sh_b, sh_a) =
                            accumulate_sample(specs, opacity, spread, |k| {
                                let (ox, oy) = offsets[k];
                                planes[plane_ids[k]].sample_zero(xf - ox, yf - oy)
                            });

                        let (out_r, out_g, out_b, out_a) = if shadow_only {
                            (sh_r, sh_g, sh_b, sh_a)
                        } else {
                            let inv_oa = (1.0 - orig_a).clamp(0.0, 1.0);
                            (
                                orig_r + sh_r * inv_oa,
                                orig_g + sh_g * inv_oa,
                                orig_b + sh_b * inv_oa,
                                (orig_a + sh_a * inv_oa).clamp(0.0, 1.0),
                            )
                        };
                        write_pixel(
                            slice, i, orig_r, orig_g, orig_b, orig_a, out_r, out_g, out_b, out_a,
                            mix,
                        );
                    }
                }
            });
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn render_multilayer_inner(
    px: &mut [f32],
    w: usize,
    h: usize,
    roi: (usize, usize, usize, usize),
    planes: &[BlurPlane],
    plane_ids: &[usize],
    specs: &[LayerSpec],
    offsets: &[(f32, f32)],
    opacity: f32,
    spread: f32,
    shadow_only: bool,
    mix: f32,
) {
    let row_stride = w * 4;
    let (_, ry0, _, ry1) = roi;
    let rh = ry1.saturating_sub(ry0);
    if rh == 0 {
        return;
    }

    // Outside the alpha ROI, orig_a == 0 so inner shadow is strictly zero.
    // Still sanitize/clear if shadow_only is true (already 0 where orig_a == 0).
    let active_slice = &mut px[ry0 * row_stride..ry1 * row_stride];
    let threads = blur::threads_for(rh);
    let chunk = rh.div_ceil(threads);
    let (rx0, _, rx1, _) = roi;

    thread::scope(|scope| {
        for (ci, slice) in active_slice.chunks_mut(chunk * row_stride).enumerate() {
            let y_start = ry0 + ci * chunk;
            scope.spawn(move || {
                let rows = slice.len() / row_stride;
                for ri in 0..rows {
                    let y = y_start + ri;
                    let yf = y as f32;
                    let base = ri * row_stride;
                    for x in rx0..rx1 {
                        let i = base + x * 4;
                        let orig_r = sanitize_f(slice[i]);
                        let orig_g = sanitize_f(slice[i + 1]);
                        let orig_b = sanitize_f(slice[i + 2]);
                        let orig_a = sanitize_f(slice[i + 3]).clamp(0.0, 1.0);
                        if orig_a <= 1e-6 {
                            continue;
                        }
                        let xf = x as f32;

                        // Linearity: blur(1 - alpha) == 1 - blur(alpha) with zero border on alpha.
                        let (sh_r, sh_g, sh_b, sh_a) =
                            accumulate_sample(specs, opacity, spread, |k| {
                                let (ox, oy) = offsets[k];
                                1.0 - planes[plane_ids[k]].sample_zero(xf - ox, yf - oy)
                            });

                        let (out_r, out_g, out_b, out_a) = if shadow_only {
                            (
                                sh_r * orig_a,
                                sh_g * orig_a,
                                sh_b * orig_a,
                                (sh_a * orig_a).clamp(0.0, 1.0),
                            )
                        } else {
                            // Porter-Duff SrcAtop: inner shadow composited strictly over orig inside orig_a.
                            let inv = (1.0 - sh_a).clamp(0.0, 1.0);
                            (
                                orig_r * inv + sh_r * orig_a,
                                orig_g * inv + sh_g * orig_a,
                                orig_b * inv + sh_b * orig_a,
                                orig_a,
                            )
                        };
                        write_pixel(
                            slice, i, orig_r, orig_g, orig_b, orig_a, out_r, out_g, out_b, out_a,
                            mix,
                        );
                    }
                }
            });
        }
    });

    // Clear any stale NaN/Inf outside ROI? No — orig_a == 0 already, keep untouched for speed.
    let _ = h;
}

#[allow(clippy::too_many_arguments)]
fn render_multilayer_radial(
    px: &mut [f32],
    w: usize,
    h: usize,
    planes: &[BlurPlane],
    plane_ids: &[usize],
    specs: &[LayerSpec],
    inv_scales: &[f32],
    cx: f32,
    cy: f32,
    opacity: f32,
    spread: f32,
    shadow_only: bool,
    mix: f32,
) {
    let row_stride = w * 4;
    let threads = blur::threads_for(h);
    let chunk = h.div_ceil(threads);
    let expected = h * row_stride;

    thread::scope(|scope| {
        for (ci, slice) in px[..expected].chunks_mut(chunk * row_stride).enumerate() {
            let y_start = ci * chunk;
            scope.spawn(move || {
                let rows = slice.len() / row_stride;
                for ri in 0..rows {
                    let y = y_start + ri;
                    let dy = y as f32 - cy;
                    let base = ri * row_stride;
                    for x in 0..w {
                        let i = base + x * 4;
                        let orig_r = sanitize_f(slice[i]);
                        let orig_g = sanitize_f(slice[i + 1]);
                        let orig_b = sanitize_f(slice[i + 2]);
                        let orig_a = sanitize_f(slice[i + 3]).clamp(0.0, 1.0);
                        let dx = x as f32 - cx;

                        let (sh_r, sh_g, sh_b, sh_a) =
                            accumulate_sample(specs, opacity, spread, |k| {
                                let inv_s = inv_scales[k];
                                let sx = cx + dx * inv_s;
                                let sy = cy + dy * inv_s;
                                planes[plane_ids[k]].sample_zero(sx, sy)
                            });

                        let (out_r, out_g, out_b, out_a) = if shadow_only {
                            (sh_r, sh_g, sh_b, sh_a)
                        } else {
                            let inv_oa = (1.0 - orig_a).clamp(0.0, 1.0);
                            (
                                orig_r + sh_r * inv_oa,
                                orig_g + sh_g * inv_oa,
                                orig_b + sh_b * inv_oa,
                                (orig_a + sh_a * inv_oa).clamp(0.0, 1.0),
                            )
                        };
                        write_pixel(
                            slice, i, orig_r, orig_g, orig_b, orig_a, out_r, out_g, out_b, out_a,
                            mix,
                        );
                    }
                }
            });
        }
    });
}

#[inline]
fn sample_alpha_zero(alpha: &[f32], w: usize, h: usize, sx: f32, sy: f32) -> f32 {
    if sx <= -1.0 || sx >= w as f32 || sy <= -1.0 || sy >= h as f32 {
        return 0.0;
    }
    let ix0 = sx.floor() as isize;
    let iy0 = sy.floor() as isize;
    let wx = sx - ix0 as f32;
    let wy = sy - iy0 as f32;
    let wi = w as isize;
    let hi = h as isize;
    let get = |ix: isize, iy: isize| -> f32 {
        if ix < 0 || ix >= wi || iy < 0 || iy >= hi {
            0.0
        } else {
            alpha[iy as usize * w + ix as usize]
        }
    };
    let a00 = get(ix0, iy0);
    let a10 = get(ix0 + 1, iy0);
    let a01 = get(ix0, iy0 + 1);
    let a11 = get(ix0 + 1, iy0 + 1);
    let top = a00 * (1.0 - wx) + a10 * wx;
    let bot = a01 * (1.0 - wx) + a11 * wx;
    top * (1.0 - wy) + bot * wy
}

#[inline]
fn long_fade(u: f32, falloff: f32) -> f32 {
    if falloff <= 0.001 {
        1.0
    } else {
        (1.0 - u).clamp(0.0, 1.0).powf(falloff * 3.0)
    }
}

#[allow(clippy::too_many_arguments)]
fn render_long_shadow(
    px: &mut [f32],
    w: usize,
    h: usize,
    src_alpha: &[f32],
    roi: (usize, usize, usize, usize),
    dx: f32,
    dy: f32,
    dist_px: f32,
    soft_px: f32,
    falloff: f32,
    spread: f32,
    scale: f32,
    opacity: f32,
    color_near: [f32; 4],
    color_far: [f32; 4],
    shadow_only: bool,
    mix: f32,
) {
    // Optionally apply choke/expand to source matte before sweeping.
    let spread_alpha_buf: Option<Vec<f32>> = if spread.abs() > 0.001 {
        let bp = blur::blur_alpha_roi(src_alpha, w, h, roi, spread.abs() * 3.0 * scale);
        let mut buf = vec![0.0f32; w * h];
        let mx0 = bp.x0.min(w);
        let my0 = bp.y0.min(h);
        let mx1 = (bp.x0 + bp.w * bp.step).min(w);
        let my1 = (bp.y0 + bp.h * bp.step).min(h);
        for y in my0..my1 {
            let yf = y as f32;
            for x in mx0..mx1 {
                buf[y * w + x] = apply_spread(bp.sample_zero(x as f32, yf), spread);
            }
        }
        Some(buf)
    } else {
        None
    };

    let alpha: &[f32] = spread_alpha_buf.as_deref().unwrap_or(src_alpha);
    let eff_roi = if spread_alpha_buf.is_some() {
        find_alpha_roi(alpha, w, h).unwrap_or(roi)
    } else {
        roi
    };

    let (rx0, ry0, rx1, ry1) = eff_roi;
    let rmin_x = rx0 as f32 - 1.0;
    let rmin_y = ry0 as f32 - 1.0;
    let rmax_x = rx1 as f32;
    let rmax_y = ry1 as f32;

    let sigma_long = (soft_px * 0.5).max(0.0);
    let blur_margin = if sigma_long > 0.05 {
        (sigma_long * 3.0).ceil() as isize + 2
    } else {
        0
    };

    // Tight swept ROI bounding box (union of source ROI and shifted endpoint, expanded by blur margin).
    let sx0 = (rx0 as f32).min(rx0 as f32 + dx * dist_px).floor() as isize - blur_margin;
    let sy0 = (ry0 as f32).min(ry0 as f32 + dy * dist_px).floor() as isize - blur_margin;
    let sx1 = (rx1 as f32).max(rx1 as f32 + dx * dist_px).ceil() as isize + blur_margin;
    let sy1 = (ry1 as f32).max(ry1 as f32 + dy * dist_px).ceil() as isize + blur_margin;

    let bx0 = sx0.max(0) as usize;
    let by0 = sy0.max(0) as usize;
    let bx1 = sx1.min(w as isize).max(0) as usize;
    let by1 = sy1.min(h as isize).max(0) as usize;
    if bx1 <= bx0 || by1 <= by0 {
        if shadow_only {
            let keep = 1.0 - mix;
            for chunk in px[..w * h * 4].chunks_exact_mut(4) {
                chunk[0] = sanitize_f(chunk[0]) * keep;
                chunk[1] = sanitize_f(chunk[1]) * keep;
                chunk[2] = sanitize_f(chunk[2]) * keep;
                chunk[3] = (sanitize_f(chunk[3]).clamp(0.0, 1.0) * keep).clamp(0.0, 1.0);
            }
        }
        return;
    }

    let rw = bx1 - bx0;
    let rh = by1 - by0;
    let n_steps = if dist_px <= 0.5 {
        0usize
    } else {
        (dist_px.ceil() as usize).clamp(1, 384)
    };
    let step_len = if n_steps > 0 {
        dist_px / n_steps as f32
    } else {
        0.0
    };
    let step_dx = dx * step_len;
    let step_dy = dy * step_len;

    // Planar premultiplied shadow buffer over the tight swept ROI.
    let mut sr = vec![0.0f32; rw * rh];
    let mut sg = vec![0.0f32; rw * rh];
    let mut sb = vec![0.0f32; rw * rh];
    let mut sa = vec![0.0f32; rw * rh];

    let threads = blur::threads_for(rh);
    let chunk = rh.div_ceil(threads);
    thread::scope(|scope| {
        for (ci, (((rr, rg), rb), ra)) in sr
            .chunks_mut(chunk * rw)
            .zip(sg.chunks_mut(chunk * rw))
            .zip(sb.chunks_mut(chunk * rw))
            .zip(sa.chunks_mut(chunk * rw))
            .enumerate()
        {
            let y_start = by0 + ci * chunk;
            scope.spawn(move || {
                let rows = ra.len() / rw;
                for ri in 0..rows {
                    let y = y_start + ri;
                    let row_off = ri * rw;
                    for rx in 0..rw {
                        let x = bx0 + rx;
                        let mut cur_x = x as f32;
                        let mut cur_y = y as f32;
                        let mut best_a = 0.0f32;
                        let mut u_sum = 0.0f32;
                        let mut col_w = 0.0f32;
                        let mut rem = 1.0f32;

                        for step in 0..=n_steps {
                            if cur_x < rmin_x
                                || cur_x > rmax_x
                                || cur_y < rmin_y
                                || cur_y > rmax_y
                            {
                                if (step_dx > 0.0 && cur_x < rmin_x)
                                    || (step_dx < 0.0 && cur_x > rmax_x)
                                    || (step_dy > 0.0 && cur_y < rmin_y)
                                    || (step_dy < 0.0 && cur_y > rmax_y)
                                {
                                    break;
                                }
                                cur_x -= step_dx;
                                cur_y -= step_dy;
                                continue;
                            }
                            let a = sample_alpha_zero(alpha, w, h, cur_x, cur_y);
                            if a > 0.0005 {
                                let u = if n_steps > 0 {
                                    step as f32 / n_steps as f32
                                } else {
                                    0.0
                                };
                                let fade = long_fade(u, falloff);
                                let ca = a * fade;
                                if ca > best_a {
                                    best_a = ca;
                                }
                                let take = a * rem;
                                u_sum += u * take;
                                col_w += take;
                                rem *= 1.0 - a;
                                if rem <= 0.01 && (falloff <= 0.001 || best_a >= fade * 0.999) {
                                    break;
                                }
                            }
                            cur_x -= step_dx;
                            cur_y -= step_dy;
                        }

                        if best_a > 1e-6 && col_w > 1e-6 {
                            let u_avg = (u_sum / col_w).clamp(0.0, 1.0);
                            let c = lerp_color(color_near, color_far, u_avg);
                            let sh_a = (best_a * opacity * c[3]).clamp(0.0, 1.0);
                            let o = row_off + rx;
                            rr[o] = c[0] * sh_a;
                            rg[o] = c[1] * sh_a;
                            rb[o] = c[2] * sh_a;
                            ra[o] = sh_a;
                        }
                    }
                }
            });
        }
    });

    if sigma_long > 0.05 {
        blur::blur_rgba_planar_roi(&mut sr, &mut sg, &mut sb, &mut sa, rw, rh, sigma_long);
    }

    // Composite premultiplied long shadow back into full frame.
    let row_stride = w * 4;
    let threads = blur::threads_for(h);
    let chunk = h.div_ceil(threads);
    let expected = h * row_stride;

    thread::scope(|scope| {
        for (ci, slice) in px[..expected].chunks_mut(chunk * row_stride).enumerate() {
            let y_start = ci * chunk;
            let sr = &sr;
            let sg = &sg;
            let sb = &sb;
            let sa = &sa;
            scope.spawn(move || {
                let rows = slice.len() / row_stride;
                for ri in 0..rows {
                    let y = y_start + ri;
                    let inside_y = y >= by0 && y < by1;
                    if !inside_y && !shadow_only {
                        continue;
                    }
                    let base = ri * row_stride;
                    for x in 0..w {
                        let i = base + x * 4;
                        let orig_r = sanitize_f(slice[i]);
                        let orig_g = sanitize_f(slice[i + 1]);
                        let orig_b = sanitize_f(slice[i + 2]);
                        let orig_a = sanitize_f(slice[i + 3]).clamp(0.0, 1.0);

                        let (sh_r, sh_g, sh_b, sh_a) = if inside_y && x >= bx0 && x < bx1 {
                            let o = (y - by0) * rw + (x - bx0);
                            (
                                sanitize_f(sr[o]).max(0.0),
                                sanitize_f(sg[o]).max(0.0),
                                sanitize_f(sb[o]).max(0.0),
                                sanitize_f(sa[o]).clamp(0.0, 1.0),
                            )
                        } else {
                            (0.0, 0.0, 0.0, 0.0)
                        };

                        let (out_r, out_g, out_b, out_a) = if shadow_only {
                            (sh_r, sh_g, sh_b, sh_a)
                        } else {
                            let inv_oa = (1.0 - orig_a).clamp(0.0, 1.0);
                            (
                                orig_r + sh_r * inv_oa,
                                orig_g + sh_g * inv_oa,
                                orig_b + sh_b * inv_oa,
                                (orig_a + sh_a * inv_oa).clamp(0.0, 1.0),
                            )
                        };
                        write_pixel(
                            slice, i, orig_r, orig_g, orig_b, orig_a, out_r, out_g, out_b, out_a,
                            mix,
                        );
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_square(w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> Vec<f32> {
        let mut px = vec![0.0f32; w * h * 4];
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * w + x) * 4;
                px[i] = 0.9;
                px[i + 1] = 0.9;
                px[i + 2] = 0.9;
                px[i + 3] = 1.0;
            }
        }
        px
    }

    fn all_finite(px: &[f32]) -> bool {
        px.iter().all(|v| v.is_finite())
    }

    #[test]
    fn padding_rules_and_caps() {
        let p = Params::default();
        assert!(padding(&p, 1.0) > 0);
        assert!(padding(&p, 1.0) <= 512);

        let mut inner = p;
        inner.mode = ShadowMode::Inner;
        assert_eq!(padding(&inner, 1.0), 0);

        let mut zero_mix = p;
        zero_mix.mix = 0.0;
        assert_eq!(padding(&zero_mix, 1.0), 0);

        let mut zero_op = p;
        zero_op.opacity = 0.0;
        assert_eq!(padding(&zero_op, 1.0), 0);

        let mut huge = p;
        huge.distance = 1000.0;
        huge.softness = 400.0;
        huge.spread = 1.0;
        assert_eq!(padding(&huge, 1.0), 512);
        assert_eq!(padding(&huge, 0.5), 256);
    }

    #[test]
    fn mix_zero_is_bit_exact_identity() {
        let mut px = make_square(64, 64, 20, 20, 44, 44);
        // Inject HDR value and a NaN to verify zero mutation when mix == 0.
        px[0] = 2.5;
        px[4] = f32::NAN;
        let orig_bits: Vec<u32> = px.iter().map(|v| v.to_bits()).collect();
        let params = Params {
            mix: 0.0,
            ..Params::default()
        };
        render(&mut px, 64, 64, 1.0, &params).unwrap();
        let after_bits: Vec<u32> = px.iter().map(|v| v.to_bits()).collect();
        assert_eq!(orig_bits, after_bits);
    }

    #[test]
    fn normal_shadow_direction_and_color_ramp() {
        let w = 160;
        let h = 160;
        let mut px = make_square(w, h, 50, 50, 80, 80);
        let params = Params {
            mode: ShadowMode::Normal,
            angle: 135.0, // down-right (+x, +y)
            distance: 40.0,
            softness: 8.0,
            opacity: 1.0,
            layers: 5,
            falloff: 0.5,
            spread: 0.0,
            color_near: [1.0, 0.0, 0.0, 1.0],
            color_far: [0.0, 0.0, 1.0, 1.0],
            shadow_only: true,
            mix: 1.0,
            ..Params::default()
        };
        render(&mut px, w, h, 1.0, &params).unwrap();
        assert!(all_finite(&px));

        // Near edge inside/next to square should be reddish; far down-right tail should be bluish.
        let near = (76 * w + 76) * 4;
        let far = (105 * w + 105) * 4;
        let opposite = (30 * w + 30) * 4;
        assert!(px[near + 3] > 0.85, "expected dense near shadow, got {}", px[near + 3]);
        assert!(px[near] > px[near + 2], "expected near red > blue");
        assert!(px[far + 3] > 0.05, "expected visible far shadow tail");
        assert!(px[far + 2] > px[far], "expected far blue > red");
        assert!(px[opposite + 3] < 0.02, "expected no shadow opposite light");
    }

    #[test]
    fn inner_shadow_clips_strictly_inside_silhouette() {
        let w = 128;
        let h = 128;
        let mut px = make_square(w, h, 32, 32, 96, 96);
        let params = Params {
            mode: ShadowMode::Inner,
            angle: 135.0, // shifts mask down-right => shadow on top-left interior edge
            distance: 16.0,
            softness: 4.0,
            opacity: 0.9,
            layers: 5,
            falloff: 0.5,
            color_near: [0.0, 0.0, 0.0, 1.0],
            color_far: [0.0, 0.0, 1.0, 1.0],
            shadow_only: false,
            mix: 1.0,
            ..Params::default()
        };
        render(&mut px, w, h, 1.0, &params).unwrap();
        assert!(all_finite(&px));

        // Outside silhouette stays exact transparent zero.
        assert_eq!(px[(10 * w + 10) * 4 + 3], 0.0);
        // Top-left interior rim should be strongly darkened by inner shadow (and deeper pixel softer).
        let tl_rim = (33 * w + 33) * 4;
        let tl_mid = (36 * w + 36) * 4;
        // Bottom-right interior rim stays bright (~0.9).
        let br = (90 * w + 90) * 4;
        assert!(px[tl_rim] < 0.45, "top-left inner rim not shadowed: {}", px[tl_rim]);
        assert!(px[tl_mid] > px[tl_rim] && px[tl_mid] < 0.80, "expected exponential falloff: rim={} mid={}", px[tl_rim], px[tl_mid]);
        assert!(px[br] > 0.85, "bottom-right inner rim unexpectedly shadowed: {}", px[br]);
    }

    #[test]
    fn radial_projection_expands_symmetrically_from_origin() {
        let w = 160;
        let h = 160;
        let mut px = make_square(w, h, 64, 64, 96, 96);
        let params = Params {
            mode: ShadowMode::Radial,
            distance: 32.0,
            softness: 6.0,
            opacity: 0.9,
            layers: 5,
            falloff: 0.4,
            origin_point: [80.0, 80.0],
            color_near: [0.2, 0.1, 0.0, 1.0],
            color_far: [0.0, 0.4, 1.0, 1.0],
            shadow_only: true,
            mix: 1.0,
            ..Params::default()
        };
        render(&mut px, w, h, 1.0, &params).unwrap();
        assert!(all_finite(&px));

        let a_left = px[(80 * w + 50) * 4 + 3];
        let a_right = px[(80 * w + 110) * 4 + 3];
        let a_top = px[(50 * w + 80) * 4 + 3];
        let a_bot = px[(110 * w + 80) * 4 + 3];
        assert!(a_left > 0.05 && a_right > 0.05 && a_top > 0.05 && a_bot > 0.05);
        assert!((a_left - a_right).abs() < 0.08);
        assert!((a_top - a_bot).abs() < 0.08);
    }

    #[test]
    fn long_shadow_continuous_sweep_and_gradient() {
        let w = 160;
        let h = 160;
        let mut px = make_square(w, h, 30, 60, 60, 90);
        let params = Params {
            mode: ShadowMode::Long,
            angle: 90.0, // straight right (+x)
            distance: 60.0,
            softness: 0.0,
            opacity: 1.0,
            falloff: 0.3,
            color_near: [1.0, 0.0, 0.0, 1.0],
            color_far: [0.0, 1.0, 0.0, 1.0],
            shadow_only: true,
            mix: 1.0,
            ..Params::default()
        };
        render(&mut px, w, h, 1.0, &params).unwrap();
        assert!(all_finite(&px));

        let p_near = (75 * w + 62) * 4;
        let p_mid = (75 * w + 90) * 4;
        let p_far = (75 * w + 115) * 4;
        let p_beyond = (75 * w + 135) * 4;
        assert!(px[p_near + 3] > 0.8);
        assert!(px[p_mid + 3] > 0.25);
        assert!(px[p_far + 3] > 0.02);
        assert!(px[p_near] > px[p_near + 1], "near should lean red");
        assert!(px[p_far + 1] > px[p_far], "far should lean green");
        assert_eq!(px[p_beyond + 3], 0.0);
    }

    #[test]
    fn nan_inf_and_hdr_safety() {
        let w = 64;
        let h = 64;
        let mut px = make_square(w, h, 20, 20, 44, 44);
        // Inject HDR pixel inside opaque region + NaN/Inf in transparent region.
        let hdr = (32 * w + 32) * 4;
        px[hdr] = 3.5;
        px[hdr + 1] = 2.0;
        px[hdr + 2] = 1.5;
        px[hdr + 3] = 1.0;
        px[0] = f32::NAN;
        px[1] = f32::INFINITY;
        px[2] = f32::NEG_INFINITY;
        px[3] = f32::NAN;

        let params = Params {
            mode: ShadowMode::Normal,
            distance: 10.0,
            softness: 8.0,
            mix: 1.0,
            ..Params::default()
        };
        render(&mut px, w, h, 1.0, &params).unwrap();
        assert!(all_finite(&px));
        // Opaque HDR pixel stays untouched in Normal mode (orig OVER shadow).
        assert!((px[hdr] - 3.5).abs() < 1e-5);
        assert!((px[hdr + 1] - 2.0).abs() < 1e-5);
    }
}
