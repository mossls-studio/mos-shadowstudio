#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 MOSSLS
"""mos_多层阴影 / mos_shadowstudio v1.0.0 comprehensive protocol, rendering,
performance, and EffectCraft CLI end-to-end verification suite.

Usage:
  python3 tools/test_helper.py [path/to/effectcraft-helper-mos-shadowstudio]
"""

import array
import json
import math
import os
import queue
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

PROTO = 1
EFFECT = "mos.shadowstudio"
HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT_DIR = os.path.join(HERE, "tests", "out")
EC_CLI = "/run/media/koggua/43B58C294509EAD9/ruanjian/EffectCraft/effectcraft-cli"

# Flat parameter indices (20 f64 slots, 0 text slots) — matches helper/src/manifest.rs
IDX = {
    "mode": 0,
    "angle": 1,
    "distance": 2,
    "softness": 3,
    "opacity": 4,
    "layers": 5,
    "falloff": 6,
    "spread": 7,
    "color_near": (8, 9, 10, 11),
    "color_far": (12, 13, 14, 15),
    "origin_point": (16, 17),
    "shadow_only": 18,
    "mix": 19,
}


class Helper:
    def __init__(self, exe, env_extra=None):
        env = dict(os.environ)
        env.pop("MOS_LANG", None)
        env.pop("MOS_NAMES_LANG", None)
        env.pop("MOS_PARAMS_LANG", None)
        if env_extra:
            env.update(env_extra)
        self.proc = subprocess.Popen(
            [exe, "--effectcraft-helper"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            env=env,
        )
        self.q = queue.Queue()
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for raw in self.proc.stdout:
            line = raw.decode("utf-8", "replace").strip()
            if not line:
                continue
            if line.startswith("@ec-helper "):
                line = line[len("@ec-helper "):]
            else:
                continue
            try:
                self.q.put(json.loads(line))
            except ValueError as e:
                self.q.put({"op": "@@bad_json", "line": line, "error": str(e)})

    def send(self, obj):
        self.proc.stdin.write((json.dumps(obj) + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def recv(self, timeout=30.0):
        return self.q.get(timeout=timeout)

    def close(self):
        try:
            self.send({"op": "shutdown"})
        except OSError:
            pass
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def make_params(w=320, h=240, origin=(0.0, 0.0), layer_size=None, **overrides):
    lw = layer_size[0] if layer_size else w
    lh = layer_size[1] if layer_size else h
    p = [
        0.0,                           # 0: mode (Normal)
        135.0,                         # 1: angle
        48.0,                          # 2: distance
        40.0,                          # 3: softness
        65.0,                          # 4: opacity
        5.0,                           # 5: layers
        55.0,                          # 6: falloff
        0.0,                           # 7: spread
        0.02, 0.03, 0.06, 1.0,         # 8..11: color_near
        0.08, 0.14, 0.28, 1.0,         # 12..15: color_far
        origin[0] + lw * 0.5,          # 16: origin_point.x (buffer px)
        origin[1] + lh * 0.5,          # 17: origin_point.y (buffer px)
        0.0,                           # 18: shadow_only
        100.0,                         # 19: mix
    ]
    for k, v in overrides.items():
        slot = IDX[k]
        if isinstance(slot, tuple):
            for i, val in zip(slot, v):
                p[i] = float(val)
        else:
            p[slot] = float(v)
    return p


def write_frame(fh, offset, floats):
    arr = array.array("f", floats)
    if sys.byteorder != "little":
        arr.byteswap()
    fh.seek(offset)
    fh.write(arr.tobytes())
    fh.flush()


def read_frame(fh, offset, count):
    fh.seek(offset)
    raw = fh.read(count * 4)
    arr = array.array("f")
    arr.frombytes(raw)
    if sys.byteorder != "little":
        arr.byteswap()
    return arr


def save_png(path, w, h, floats, checkerboard=True):
    """Save premultiplied RGBA f32 buffer as 8-bit PNG (optionally over subtle checkerboard)."""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        row_base = y * w * 4
        for x in range(w):
            i = row_base + x * 4
            r, g, b, a = floats[i], floats[i + 1], floats[i + 2], floats[i + 3]
            if not math.isfinite(r): r = 0.0
            if not math.isfinite(g): g = 0.0
            if not math.isfinite(b): b = 0.0
            if not math.isfinite(a): a = 0.0
            a = max(0.0, min(1.0, a))
            if checkerboard:
                bg = 0.90 if ((x // 16 + y // 16) % 2 == 0) else 0.78
                dr = max(0.0, min(1.0, r + bg * (1.0 - a)))
                dg = max(0.0, min(1.0, g + bg * (1.0 - a)))
                db = max(0.0, min(1.0, b + bg * (1.0 - a)))
                da = 1.0
            else:
                if a > 1e-6:
                    dr = max(0.0, min(1.0, r / a))
                    dg = max(0.0, min(1.0, g / a))
                    db = max(0.0, min(1.0, b / a))
                else:
                    dr = dg = db = 0.0
                da = a
            raw.extend((int(dr * 255 + 0.5), int(dg * 255 + 0.5), int(db * 255 + 0.5), int(da * 255 + 0.5)))

    def chunk(tag, data):
        c = tag + data
        return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def make_badge_canvas(w, h, pad=0, radius_frac=0.22):
    """Create a crisp premultiplied rounded-disc + bar graphic inside a padded transparent canvas."""
    buf = array.array("f", [0.0]) * (w * h * 4)
    cx = w * 0.5
    cy = h * 0.5
    lw = w - 2 * pad
    lh = h - 2 * pad
    rad = min(lw, lh) * radius_frac
    for y in range(h):
        for x in range(w):
            dx = x - cx
            dy = y - cy
            d = math.hypot(dx, dy)
            # Outer orange/gold disc with a crisp inner ring hole to showcase inner & radial shadows
            outer = max(0.0, min(1.0, rad - d + 0.7))
            hole = max(0.0, min(1.0, d - rad * 0.36 + 0.7))
            a = outer * hole
            if a <= 0.0:
                continue
            t = max(0.0, min(1.0, (dy / max(rad, 1.0)) * 0.5 + 0.5))
            r = 0.98 * (1.0 - t) + 0.92 * t
            g = 0.78 * (1.0 - t) + 0.38 * t
            b = 0.25 * (1.0 - t) + 0.16 * t
            i = (y * w + x) * 4
            buf[i] = r * a
            buf[i + 1] = g * a
            buf[i + 2] = b * a
            buf[i + 3] = a
    return buf


def validate_manifest(m, lang):
    assert m["api"] == 2, f"Expected api=2, got {m['api']}"
    assert m["id"] == EFFECT, f"Expected id={EFFECT}, got {m['id']}"
    if lang == "zh":
        assert m["category"] == "MOS 视效", m["category"]
        assert m["name"] == "mos_多层阴影", m["name"]
    else:
        assert m["category"] == "MOS VFX", m["category"]
        assert m["name"] == "mos_shadowstudio", m["name"]
    assert m.get("description"), "Empty description"

    params = m["params"]
    seen = set()
    flat_slots = 0
    for p in params:
        pid = p["id"]
        assert pid not in seen, f"Duplicate param id: {pid}"
        seen.add(pid)
        assert p["name"], f"Missing name for {pid}"
        t = p["type"]
        if t == "slider":
            assert p["min"] <= p["default"] <= p["max"], f"Bad slider range: {pid}"
            if "sliderMin" in p and "sliderMax" in p:
                assert p["sliderMin"] <= p["sliderMax"], f"Bad sliderMin/Max: {pid}"
            flat_slots += 1
        elif t == "popup":
            opts = p["options"]
            assert isinstance(opts, list) and len(opts) >= 2
            assert isinstance(p["default"], int) and 0 <= p["default"] < len(opts)
            flat_slots += 1
        elif t in ("angle", "checkbox", "layer"):
            flat_slots += 1
        elif t == "point":
            assert len(p["default"]) == 2
            flat_slots += 2
        elif t == "point3":
            assert len(p["default"]) == 3
            flat_slots += 3
        elif t == "color":
            assert len(p["default"]) == 4
            flat_slots += 4
        elif t in ("text", "hidden"):
            pass
        else:
            raise AssertionError(f"Unknown param type: {t}")
    assert flat_slots == 20, f"Expected 20 flat slots, got {flat_slots}"
    return params


def check_i18n(exe, shm_path):
    manifests = {}
    for lang in ("zh", "en"):
        h = Helper(exe, {"MOS_LANG": lang})
        try:
            h.send({"op": "hello", "version": PROTO, "frames": shm_path})
            hello = h.recv()
            assert hello["op"] == "hello" and hello["version"] == PROTO, hello
            expected_name = "mos_多层阴影" if lang == "zh" else "mos_shadowstudio"
            assert hello["name"] == expected_name, f"hello name mismatch ({lang}): {hello}"

            h.send({"op": "ping"})
            assert h.recv()["op"] == "pong"

            h.send({"op": "describe"})
            desc = h.recv()
            assert desc["op"] == "effects" and len(desc["effects"]) == 1, desc
            assert desc["effects"][0]["padding"] is True, "padding must be true"
            m = desc["effects"][0]["manifest"]
            manifests[lang] = (m, validate_manifest(m, lang))
        finally:
            h.close()

    zh_p = manifests["zh"][1]
    en_p = manifests["en"][1]
    assert len(zh_p) == len(en_p)
    for zp, ep in zip(zh_p, en_p):
        assert zp["id"] == ep["id"] and zp["type"] == ep["type"]
        if zp["type"] == "popup":
            assert len(zp["options"]) == len(ep["options"]), f"popup length mismatch on {zp['id']}"
            assert zp["options"] != ep["options"], f"popup not localized on {zp['id']}"
        assert zp["name"] != ep["name"], f"param name not localized on {zp['id']}"
        if "group" in zp:
            assert zp["group"] != ep["group"], f"group not localized on {zp['id']}"
    print("[PASS] hello + ping + describe (zh & en manifests, groups, popup lengths)")


def assert_all_finite(buf, label):
    for v in buf:
        if not math.isfinite(v):
            raise AssertionError(f"Non-finite pixel value in {label}: {v}")


def render_case(h, fh, src, w, h_px, params, scale=1.0, origin=(0.0, 0.0), layer_size=None, label="case", check_finite=True):
    lw, lh = layer_size if layer_size else (w - 2 * origin[0], h_px - 2 * origin[1])
    write_frame(fh, 0, src)
    t0 = time.perf_counter()
    h.send({
        "op": "render",
        "effect": EFFECT,
        "instance": 1,
        "time": 0.0,
        "frame": {"offset": 0, "width": w, "height": h_px, "origin": list(origin), "scale": scale},
        "layer_size": [lw, lh],
        "flat": params,
        "texts": [],
    })
    resp = h.recv()
    dt_ms = (time.perf_counter() - t0) * 1000.0
    assert resp["op"] == "done", f"{label} failed: {resp}"
    out = read_frame(fh, 0, w * h_px * 4)
    if check_finite:
        assert_all_finite(out, label)
    return out, dt_ms


def ask_padding(h, params, scale=1.0, layer_size=(320.0, 240.0)):
    h.send({
        "op": "padding",
        "effect": EFFECT,
        "instance": 1,
        "time": 0.0,
        "scale": scale,
        "layer_size": list(layer_size),
        "flat": params,
        "texts": [],
    })
    resp = h.recv()
    assert resp["op"] == "padding", resp
    return resp["pixels"]


def test_modes_and_semantics(exe, shm_path):
    os.makedirs(OUT_DIR, exist_ok=True)
    h = Helper(exe, {"MOS_LANG": "en"})
    try:
        h.send({"op": "hello", "version": PROTO, "frames": shm_path})
        assert h.recv()["op"] == "hello"

        with open(shm_path, "r+b") as fh:
            # 1) Padding checks
            p_norm = make_params(distance=48, softness=40, opacity=65, mix=100)
            pad_1x = ask_padding(h, p_norm, scale=1.0)
            pad_half = ask_padding(h, p_norm, scale=0.5)
            assert 0 < pad_1x <= 512, f"bad 1x padding: {pad_1x}"
            assert 0 < pad_half < pad_1x, f"bad 0.5x padding: {pad_half} vs {pad_1x}"
            assert ask_padding(h, make_params(mode=1), scale=1.0) == 0, "Inner must have padding 0"
            assert ask_padding(h, make_params(mix=0), scale=1.0) == 0, "mix=0 must have padding 0"
            assert ask_padding(h, make_params(opacity=0), scale=1.0) == 0, "opacity=0 must have padding 0"
            assert ask_padding(h, make_params(distance=1000, softness=400, spread=100), scale=1.0) == 512
            assert ask_padding(h, make_params(distance=1000, softness=400, spread=100), scale=0.5) == 256
            print(f"[PASS] padding (1x={pad_1x}px, 0.5x={pad_half}px, cap=512, inner/mix0/op0=0)")

            # 2) Visual canvas with badge
            w, hp, pad = 400, 320, 80
            badge = make_badge_canvas(w, hp, pad=pad)
            save_png(os.path.join(OUT_DIR, "00_input.png"), w, hp, badge)

            # 2a) mix=0 bit-exact identity (with injected HDR + NaN)
            dirty = array.array("f", badge)
            dirty[0] = 3.25
            dirty[4] = float("nan")
            dirty_bytes = dirty.tobytes()
            out_mix0, _ = render_case(h, fh, dirty, w, hp, make_params(w, hp, mix=0.0), label="mix0", check_finite=False)
            assert out_mix0.tobytes() == dirty_bytes, "mix=0 is not bit-exact identity!"
            print("[PASS] mix=0 bit-exact identity")

            # 2b) Mode 0: Normal Soft Shadow + color ramp + shadow_only
            p_m0 = make_params(
                w, hp, mode=0, angle=135, distance=44, softness=36, opacity=80,
                layers=6, falloff=55, spread=0,
                color_near=(0.95, 0.12, 0.18, 1.0),
                color_far=(0.08, 0.35, 0.98, 1.0),
            )
            out_m0, dt0 = render_case(h, fh, badge, w, hp, p_m0, label="mode0_normal")
            save_png(os.path.join(OUT_DIR, "01_normal_ramp.png"), w, hp, out_m0)

            p_m0_so = make_params(
                w, hp, mode=0, angle=135, distance=44, softness=24, opacity=100,
                layers=5, falloff=50, shadow_only=1.0,
                color_near=(1.0, 0.0, 0.0, 1.0),
                color_far=(0.0, 0.0, 1.0, 1.0),
            )
            out_m0_so, _ = render_case(h, fh, badge, w, hp, p_m0_so, label="mode0_shadow_only")
            save_png(os.path.join(OUT_DIR, "01b_normal_shadow_only.png"), w, hp, out_m0_so)
            # Check shadow RGB carries non-zero premultiplied alpha & near=red vs far=blue
            # Badge rad = 160 * 0.22 = 35.2 -> outer +45° rim is (225, 185); tail extends to ~(256, 216).
            near_i = (184 * w + 224) * 4
            far_i = (214 * w + 254) * 4
            assert out_m0_so[near_i + 3] > 0.25 and out_m0_so[near_i] > out_m0_so[near_i + 2], (
                f"near ramp failed: rgba=({out_m0_so[near_i]:.3f},{out_m0_so[near_i+1]:.3f},{out_m0_so[near_i+2]:.3f},{out_m0_so[near_i+3]:.3f})"
            )
            assert out_m0_so[far_i + 3] > 0.02 and out_m0_so[far_i + 2] > out_m0_so[far_i], (
                f"far ramp failed: rgba=({out_m0_so[far_i]:.3f},{out_m0_so[far_i+1]:.3f},{out_m0_so[far_i+2]:.3f},{out_m0_so[far_i+3]:.3f})"
            )
            # Verify premul integrity: every pixel with alpha==0 has rgb==0
            bad_premul = 0
            for idx in range(0, len(out_m0_so), 4):
                if out_m0_so[idx + 3] == 0.0 and (out_m0_so[idx] > 1e-6 or out_m0_so[idx + 1] > 1e-6 or out_m0_so[idx + 2] > 1e-6):
                    bad_premul += 1
            assert bad_premul == 0, f"Found {bad_premul} non-zero RGB pixels with alpha=0"
            print(f"[PASS] Mode 0 Normal Soft Shadow + near/far color ramp + shadow_only ({dt0:.1f} ms)")

            # 2c) Mode 1: Inner Shadow (strictly clipped inside silhouette)
            p_m1 = make_params(
                w, hp, mode=1, angle=135, distance=18, softness=10, opacity=85,
                layers=5, falloff=50,
                color_near=(0.05, 0.02, 0.14, 1.0),
                color_far=(0.25, 0.08, 0.55, 1.0),
            )
            out_m1, dt1 = render_case(h, fh, badge, w, hp, p_m1, label="mode1_inner")
            save_png(os.path.join(OUT_DIR, "02_inner_shadow.png"), w, hp, out_m1)
            # Every pixel strictly transparent in input must remain transparent
            leaked = 0
            diff_in = 0
            for idx in range(0, len(badge), 4):
                if badge[idx + 3] == 0.0 and out_m1[idx + 3] != 0.0:
                    leaked += 1
                elif badge[idx + 3] > 0.9 and abs(out_m1[idx] - badge[idx]) > 0.05:
                    diff_in += 1
            assert leaked == 0, f"Inner shadow leaked outside silhouette at {leaked} px"
            assert diff_in > 100, f"Inner shadow barely changed interior ({diff_in} px)"
            print(f"[PASS] Mode 1 Inner Shadow strictly clipped ({diff_in} interior px shadowed, {dt1:.1f} ms)")

            # 2d) Mode 2: Radial Projection (origin_point in buffer px!)
            p_m2 = make_params(
                w, hp, origin=(pad, pad), layer_size=(w - 2 * pad, hp - 2 * pad),
                mode=2, distance=42, softness=20, opacity=80, layers=6, falloff=45,
                origin_point=(w * 0.5 - 35, hp * 0.5 - 25),
                color_near=(0.12, 0.05, 0.25, 1.0),
                color_far=(0.05, 0.65, 0.95, 1.0),
            )
            out_m2, dt2 = render_case(h, fh, badge, w, hp, p_m2, origin=(pad, pad), label="mode2_radial")
            save_png(os.path.join(OUT_DIR, "03_radial_projection.png"), w, hp, out_m2)
            # Verify projection extends strongly toward bottom-right away from upper-left origin_point
            br_alpha = out_m2[(200 * w + 245) * 4 + 3]
            tl_alpha = out_m2[(120 * w + 155) * 4 + 3]
            assert br_alpha > 0.08 and br_alpha > tl_alpha * 2.0, f"Radial asymmetry failed: br={br_alpha}, tl={tl_alpha}"
            print(f"[PASS] Mode 2 Radial Projection (br={br_alpha:.3f} > tl={tl_alpha:.3f}, {dt2:.1f} ms)")

            # 2e) Mode 3: Long Shadow
            p_m3 = make_params(
                w, hp, mode=3, angle=135, distance=95, softness=4, opacity=85,
                falloff=40,
                color_near=(0.16, 0.08, 0.35, 1.0),
                color_far=(0.05, 0.55, 0.85, 1.0),
            )
            out_m3, dt3 = render_case(h, fh, badge, w, hp, p_m3, label="mode3_long")
            save_png(os.path.join(OUT_DIR, "04_long_shadow.png"), w, hp, out_m3)
            tail_a = out_m3[(238 * w + 278) * 4 + 3]
            assert tail_a > 0.03, f"Long shadow tail missing: {tail_a}"
            print(f"[PASS] Mode 3 Long Shadow (tail_a={tail_a:.3f}, {dt3:.1f} ms)")

            # 2f) Spread test (expand vs choke on shadow_only)
            p_sp_neg = make_params(w, hp, mode=0, distance=0, softness=24, opacity=100, spread=-60, shadow_only=1.0)
            p_sp_pos = make_params(w, hp, mode=0, distance=0, softness=24, opacity=100, spread=60, shadow_only=1.0)
            out_neg, _ = render_case(h, fh, badge, w, hp, p_sp_neg, label="spread_neg")
            out_pos, _ = render_case(h, fh, badge, w, hp, p_sp_pos, label="spread_pos")
            cov_neg = sum(out_neg[i + 3] for i in range(0, len(out_neg), 4))
            cov_pos = sum(out_pos[i + 3] for i in range(0, len(out_pos), 4))
            assert cov_pos > cov_neg * 1.4, f"Spread expand/choke ineffective: neg={cov_neg:.1f}, pos={cov_pos:.1f}"
            print(f"[PASS] Spread choke/expand (neg={cov_neg:.0f} < pos={cov_pos:.0f})")

            # 2g) scale=0.5 proportional rendering check
            hw, hh = w // 2, hp // 2
            hbadge = make_badge_canvas(hw, hh, pad=pad // 2)
            out_half, _ = render_case(
                h, fh, hbadge, hw, hh,
                make_params(hw, hh, mode=0, angle=135, distance=44, softness=24, opacity=90, shadow_only=1.0),
                scale=0.5, origin=(pad / 2, pad / 2), layer_size=(w - 2 * pad, hp - 2 * pad), label="scale_half",
            )
            half_cov = sum(out_half[i + 3] for i in range(0, len(out_half), 4))
            assert half_cov > 100.0, f"scale=0.5 shadow missing: {half_cov}"
            print(f"[PASS] scale=0.5 proportional render (coverage={half_cov:.0f})")

            # 2h) NaN/Inf safety check
            nan_in = array.array("f", badge)
            nan_in[0] = float("nan")
            nan_in[1] = float("inf")
            nan_in[2] = float("-inf")
            nan_in[3] = float("nan")
            mid_i = (hp // 2 * w + w // 2) * 4
            nan_in[mid_i] = float("nan")
            nan_in[mid_i + 3] = float("inf")
            out_nan, _ = render_case(h, fh, nan_in, w, hp, p_m0, label="nan_inf")
            assert_all_finite(out_nan, "nan_inf")
            print("[PASS] NaN/Inf input sanitization")

            # 2i) 1080p performance benchmark (Normal & Long)
            bw, bh = 1920, 1080
            fhd = make_badge_canvas(bw, bh, pad=220)
            p_fhd_n = make_params(bw, bh, mode=0, distance=48, softness=40, layers=5, falloff=55)
            _, ms_norm = render_case(h, fh, fhd, bw, bh, p_fhd_n, label="1080p_normal")
            p_fhd_l = make_params(bw, bh, mode=3, angle=135, distance=120, softness=6, falloff=40)
            _, ms_long = render_case(h, fh, fhd, bw, bh, p_fhd_l, label="1080p_long")
            print(f"[PASS] 1080p benchmark: Normal={ms_norm:.1f} ms, Long={ms_long:.1f} ms")
    finally:
        h.close()


def test_effectcraft_e2e(exe):
    if not os.path.isfile(EC_CLI):
        print(f"[WARN] effectcraft-cli not found at {EC_CLI}; skipping E2E")
        return

    os.makedirs(OUT_DIR, exist_ok=True)
    out_prefix = os.path.join(OUT_DIR, "ec_e2e.png")
    expected_png = os.path.join(OUT_DIR, "ec_e2e_00000.png")
    for p in (out_prefix, expected_png):
        if os.path.exists(p):
            os.remove(p)

    # First verify EffectCraft recognizes our helper & effect ID and apply it on a solid/shape layer.
    cmds = [
        {"command": "comp.new", "params": {"name": "ShadowE2E", "width": 640, "height": 360, "frameRate": 30, "duration": 2.0, "background": [0.92, 0.94, 0.96]}},
        {"command": "layer.newShape", "params": {"kind": "rounded", "name": "Card", "size": [220, 140], "fill": [0.98, 0.55, 0.18], "position": [320, 180]}},
        {"command": "effect.apply", "params": {"effect": EFFECT}},
        {"command": "renderQueue.add", "params": {"comp": "ShadowE2E", "format": "png", "output": out_prefix, "timeSpan": "custom", "start": 0.0, "end": 0.034}},
        {"command": "renderQueue.render", "params": {"wait": True}},
    ]
    payload = "\n".join(json.dumps(c) for c in cmds) + "\n"
    env = dict(os.environ)
    env["EFFECTCRAFT_HELPERS"] = "1"
    env["EFFECTCRAFT_HELPER_PATH"] = exe

    proc = subprocess.run(
        [EC_CLI, "run", "--commands", "-"],
        input=payload,
        text=True,
        capture_output=True,
        env=env,
        timeout=120,
    )
    if proc.returncode != 0:
        raise AssertionError(
            f"effectcraft-cli E2E failed (exit {proc.returncode}):\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )

    rendered = expected_png if os.path.isfile(expected_png) else out_prefix
    assert os.path.isfile(rendered), f"Expected PNG not produced. stdout={proc.stdout} stderr={proc.stderr}"
    size = os.path.getsize(rendered)
    assert size > 1000, f"Rendered PNG unexpectedly small ({size} bytes): {rendered}"
    with open(rendered, "rb") as f:
        sig = f.read(8)
    assert sig == b"\x89PNG\r\n\x1a\n", f"Invalid PNG signature in {rendered}"
    print(f"[PASS] effectcraft-cli E2E render -> {rendered} ({size} bytes)")


def main():
    exe = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
        HERE, "helper", "target", "release", "effectcraft-helper-mos-shadowstudio"
    )
    if not os.path.isfile(exe):
        print(f"Helper binary not found: {exe}", file=sys.stderr)
        sys.exit(2)

    fd, shm_path = tempfile.mkstemp(prefix="ec_mos_shadowstudio_", suffix=".f32")
    try:
        # Allocate 64 MiB frame exchange file (fits 1920x1080 RGBA f32 = ~33 MiB with headroom)
        os.ftruncate(fd, 64 * 1024 * 1024)
        os.close(fd)
        check_i18n(exe, shm_path)
        test_modes_and_semantics(exe, shm_path)
        test_effectcraft_e2e(exe)
        print("ALL CHECKS PASSED")
    finally:
        if os.path.exists(shm_path):
            os.remove(shm_path)


if __name__ == "__main__":
    main()
