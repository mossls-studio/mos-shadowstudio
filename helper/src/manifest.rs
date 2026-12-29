// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 MOSSLS

//! EffectCraft API 2 JSON manifest and flat parameter decoding for `mos.shadowstudio`.

use crate::engine::{self, Params, ShadowMode};
use serde_json::{json, Value};

pub const EFFECT_ID: &str = "mos.shadowstudio";

// Flat parameter indices (20 f64 slots total, 0 text slots).
pub const I_MODE: usize = 0;
pub const I_ANGLE: usize = 1;
pub const I_DISTANCE: usize = 2;
pub const I_SOFTNESS: usize = 3;
pub const I_OPACITY: usize = 4;
pub const I_ORIGIN_X: usize = 5;
pub const I_ORIGIN_Y: usize = 6;

pub const I_LAYERS: usize = 7;
pub const I_FALLOFF: usize = 8;
pub const I_SPREAD: usize = 9;

pub const I_COLOR_NEAR_R: usize = 10;
pub const I_COLOR_NEAR_G: usize = 11;
pub const I_COLOR_NEAR_B: usize = 12;
pub const I_COLOR_NEAR_A: usize = 13;

pub const I_COLOR_FAR_R: usize = 14;
pub const I_COLOR_FAR_G: usize = 15;
pub const I_COLOR_FAR_B: usize = 16;
pub const I_COLOR_FAR_A: usize = 17;

pub const I_SHADOW_ONLY: usize = 18;
pub const I_MIX: usize = 19;

pub fn manifest() -> Value {
    json!({
        "api": 2,
        "id": EFFECT_ID,
        "name": "mos_多层阴影",
        "category": "MOS 视效",
        "version": "1.0.0",
        "author": "MOSSLS",
        "description": "多层衰减阴影工作室：通过指数分布的多层柔影模拟自然接触阴影与环境光遮蔽（AO），支持常规柔影、内阴影、径向投影与连续长阴影四种模式，并提供近/远双色渐变、扩展/收缩与自动画布外扩。",
        "params": [
            {
                "id": "mode",
                "name": "阴影模式",
                "type": "popup",
                "options": ["常规柔影", "内阴影", "径向投影", "长阴影"],
                "default": 0,
                "group": "基础投影"
            },
            {
                "id": "angle",
                "name": "阴影角度",
                "type": "angle",
                "default": 135,
                "group": "基础投影"
            },
            {
                "id": "distance",
                "name": "阴影距离 px",
                "type": "slider",
                "default": 48,
                "min": 0,
                "max": 1000,
                "sliderMin": 0,
                "sliderMax": 300,
                "decimals": 1,
                "group": "基础投影"
            },
            {
                "id": "softness",
                "name": "柔化半径 px",
                "type": "slider",
                "default": 40,
                "min": 0,
                "max": 400,
                "sliderMin": 0,
                "sliderMax": 150,
                "decimals": 1,
                "group": "基础投影"
            },
            {
                "id": "opacity",
                "name": "不透明度 %",
                "type": "slider",
                "default": 65,
                "min": 0,
                "max": 100,
                "decimals": 1,
                "group": "基础投影"
            },
            {
                "id": "origin_point",
                "name": "投影中心",
                "type": "point",
                "default": [0.5, 0.5],
                "group": "基础投影"
            },
            {
                "id": "layers",
                "name": "阴影层数",
                "type": "slider",
                "integer": true,
                "default": 5,
                "min": 2,
                "max": 8,
                "sliderMin": 2,
                "sliderMax": 8,
                "decimals": 0,
                "group": "分层与衰减"
            },
            {
                "id": "falloff",
                "name": "衰减强度 %",
                "type": "slider",
                "default": 55,
                "min": 0,
                "max": 100,
                "decimals": 1,
                "group": "分层与衰减"
            },
            {
                "id": "spread",
                "name": "扩展 / 收缩 %",
                "type": "slider",
                "default": 0,
                "min": -100,
                "max": 100,
                "decimals": 1,
                "group": "分层与衰减"
            },
            {
                "id": "color_near",
                "name": "近处颜色",
                "type": "color",
                "default": [0.02, 0.03, 0.06, 1.0],
                "group": "颜色渐变"
            },
            {
                "id": "color_far",
                "name": "远处颜色",
                "type": "color",
                "default": [0.08, 0.14, 0.28, 1.0],
                "group": "颜色渐变"
            },
            {
                "id": "shadow_only",
                "name": "仅显示阴影",
                "type": "checkbox",
                "default": false,
                "group": "输出"
            },
            {
                "id": "mix",
                "name": "混合 %",
                "type": "slider",
                "default": 100,
                "min": 0,
                "max": 100,
                "decimals": 1,
                "group": "输出"
            }
        ]
    })
}

#[inline]
fn get_f(flat: &[f64], idx: usize, default: f32) -> f32 {
    flat.get(idx)
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| v as f32)
        .unwrap_or(default)
}

#[inline]
fn get_b(flat: &[f64], idx: usize, default: bool) -> bool {
    flat.get(idx)
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| v >= 0.5)
        .unwrap_or(default)
}

#[inline]
fn get_i(flat: &[f64], idx: usize, default: i32) -> i32 {
    flat.get(idx)
        .copied()
        .filter(|v| v.is_finite())
        .map(|v| v.round() as i32)
        .unwrap_or(default)
}

fn parse_mode(flat: &[f64]) -> ShadowMode {
    match get_i(flat, I_MODE, 0) {
        1 => ShadowMode::Inner,
        2 => ShadowMode::Radial,
        3 => ShadowMode::Long,
        _ => ShadowMode::Normal,
    }
}

/// Decode flattened EffectCraft API 2 parameter slices into typed [`Params`].
///
/// `point` parameters arrive already in buffer coordinates; `origin` and
/// `layer_size` are used only as a fallback when `flat` omits `origin_point`.
pub fn parse_params(
    flat: &[f64],
    _texts: &[String],
    origin: [f64; 2],
    layer_size: [f64; 2],
    scale: f64,
) -> Params {
    let s = if scale.is_finite() && scale > 0.0 {
        scale as f32
    } else {
        1.0
    };
    let def_cx = origin[0] as f32 + layer_size[0].max(0.0) as f32 * s * 0.5;
    let def_cy = origin[1] as f32 + layer_size[1].max(0.0) as f32 * s * 0.5;

    Params {
        mode: parse_mode(flat),
        angle: get_f(flat, I_ANGLE, 135.0),
        distance: get_f(flat, I_DISTANCE, 48.0).clamp(0.0, 1000.0),
        softness: get_f(flat, I_SOFTNESS, 40.0).clamp(0.0, 400.0),
        opacity: (get_f(flat, I_OPACITY, 65.0) / 100.0).clamp(0.0, 1.0),
        layers: get_i(flat, I_LAYERS, 5).clamp(2, 8) as u32,
        falloff: (get_f(flat, I_FALLOFF, 55.0) / 100.0).clamp(0.0, 1.0),
        spread: (get_f(flat, I_SPREAD, 0.0) / 100.0).clamp(-1.0, 1.0),
        color_near: [
            get_f(flat, I_COLOR_NEAR_R, 0.02).max(0.0),
            get_f(flat, I_COLOR_NEAR_G, 0.03).max(0.0),
            get_f(flat, I_COLOR_NEAR_B, 0.06).max(0.0),
            get_f(flat, I_COLOR_NEAR_A, 1.0).clamp(0.0, 1.0),
        ],
        color_far: [
            get_f(flat, I_COLOR_FAR_R, 0.08).max(0.0),
            get_f(flat, I_COLOR_FAR_G, 0.14).max(0.0),
            get_f(flat, I_COLOR_FAR_B, 0.28).max(0.0),
            get_f(flat, I_COLOR_FAR_A, 1.0).clamp(0.0, 1.0),
        ],
        origin_point: [
            get_f(flat, I_ORIGIN_X, def_cx),
            get_f(flat, I_ORIGIN_Y, def_cy),
        ],
        shadow_only: get_b(flat, I_SHADOW_ONLY, false),
        mix: (get_f(flat, I_MIX, 100.0) / 100.0).clamp(0.0, 1.0),
    }
}

pub fn padding_from_flat(flat: &[f64], scale: f64) -> u32 {
    let params = parse_params(flat, &[], [0.0, 0.0], [0.0, 0.0], scale);
    engine::padding(&params, scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_schema_is_valid() {
        let m = manifest();
        assert_eq!(m["api"], 2);
        assert_eq!(m["id"], EFFECT_ID);
        let params = m["params"].as_array().unwrap();
        let mut flat_count = 0usize;
        for p in params {
            match p["type"].as_str().unwrap() {
                "slider" => {
                    let min = p["min"].as_f64().unwrap();
                    let def = p["default"].as_f64().unwrap();
                    let max = p["max"].as_f64().unwrap();
                    assert!(min <= def && def <= max, "bad slider range on {}", p["id"]);
                    if let (Some(smin), Some(smax)) =
                        (p.get("sliderMin").and_then(|v| v.as_f64()), p.get("sliderMax").and_then(|v| v.as_f64()))
                    {
                        assert!(smin <= smax, "bad sliderMin/Max on {}", p["id"]);
                    }
                    flat_count += 1;
                }
                "popup" => {
                    let opts = p["options"].as_array().unwrap();
                    let def = p["default"].as_u64().unwrap() as usize;
                    assert!(def < opts.len());
                    flat_count += 1;
                }
                "angle" | "checkbox" | "layer" => flat_count += 1,
                "point" => flat_count += 2,
                "point3" => flat_count += 3,
                "color" => flat_count += 4,
                "text" | "hidden" => {}
                other => panic!("unknown param type {other}"),
            }
        }
        assert_eq!(flat_count, 20);
    }
}
