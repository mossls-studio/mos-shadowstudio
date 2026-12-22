# mos_多层阴影 / mos_shadowstudio

EffectCraft API 2 外部效果辅助程序（`mos.shadowstudio`，分类 `MOS 视效 / MOS VFX`）。

- 对应 AE 原插件概念：Shadow Studio (`JWSS`) 多层衰减阴影
- 当前版本：**v1.0.0**
- 许可：**Apache-2.0**（见 `LICENSE`）

## 核心特性

1. **常规柔影 (`Normal Soft Shadow`)**：指数分布的多层偏移 + 渐进式高斯柔化，模拟自然接触阴影（AO）与柔和环境光尾影。
2. **内阴影 (`Inner Shadow`)**：多层反转 Alpha 遮罩投影，利用高斯线性性 `blur(1 - α) = 1 - blur(α)` 与 Porter-Duff `SrcAtop` 严格裁剪于原图层轮廓之内，不外溢、不扩画布。
3. **径向投影 (`Radial Projection`)**：以 `origin_point`（缓冲像素坐标）为中心的多层透视缩放投影，自动计算角点最大距离防止极端变形与画布裁切。
4. **长阴影 (`Long Shadow`)**：沿方向射线连续扫掠（带早停优化、亚像素双线性采样、距离衰减与近/远双色渐变），支持可选柔化与扩展/收缩。
5. **色彩与合成细节**：
   - `color_near` / `color_far` 近远双色平滑过渡（前向优先累积 + 预乘 RGBA `f32` 安全处理）。
   - `spread` 负值收缩、正值扩展遮罩边界。
   - `shadow_only` 仅输出带非零预乘 Alpha 的阴影层（避免被 EffectCraft `over` 合成丢弃 RGB）。
   - `mix = 0` 位级精确直通（bit-exact identity），全程防御 `NaN`/`Inf` 并保留前景 HDR 值。
   - 自动画布外扩（`padding: true`，1× 分辨率下上限 `512 px`；内阴影 / `mix = 0` / `opacity = 0` 时返回 `0`）。
   - `std::thread::scope` 多核并行 + ROI 裁剪 + 精确质心下采样 3-pass 分离盒式高斯近似。

## 阴影角度约定

遵循 After Effects `Drop Shadow` **Direction** 约定（从 12 点钟方向顺时针）：

- `0°`：阴影投向正上 `(0, -1)`
- `90°`：阴影投向正右 `(+1, 0)`
- `135°`（默认）：阴影投向右下 `(+0.707, +0.707)`
- `180°`：阴影投向正下 `(0, +1)`
- `270°`：阴影投向正左 `(-1, 0)`

公式：`dx = sin(angle)`, `dy = -cos(angle)`。在内阴影模式下，相同 `(dx, dy)` 偏移遮挡 Alpha 遮罩，阴影落在迎光侧内缘。

## 参数总览（20 个 flat 槽位，0 个 text 槽位）

| 参数 ID | 类型 | 默认值 | 分组 | 说明 |
| --- | --- | --- | --- | --- |
| `mode` | popup | `0`（常规柔影） | 顶层 | 常规柔影 / 内阴影 / 径向投影 / 长阴影 |
| `angle` | angle | `135` | 顶层 | 阴影投射方向（度） |
| `distance` | slider | `48` | 顶层 | 投影距离 px（按 `frame.scale` 缩放） |
| `softness` | slider | `40` | 顶层 | 最大柔化半径 px（按 `frame.scale` 缩放） |
| `opacity` | slider | `65` | 顶层 | 总体阴影不透明度 % |
| `layers` | slider (int) | `5`（2..8） | 分层与衰减 | 叠加阴影层数 |
| `falloff` | slider | `55` | 分层与衰减 | 距离与透明度指数衰减 % |
| `spread` | slider | `0`（-100..100） | 分层与衰减 | 阴影遮罩收缩 / 扩展 % |
| `color_near` | color | `[0.02, 0.03, 0.06, 1.0]` | 颜色渐变 | 近处接触阴影颜色 |
| `color_far` | color | `[0.08, 0.14, 0.28, 1.0]` | 颜色渐变 | 远处尾影颜色 |
| `origin_point` | point | `[0.5, 0.5]` | 径向投影 | 径向投影中心（渲染时为缓冲像素坐标） |
| `shadow_only` | checkbox | `false` | 输出 | 仅输出阴影层 |
| `mix` | slider | `100` | 输出 | 干湿混合 %（0 为位级直通） |

## 目录结构

```text
mos_多层阴影/
  helper/
    Cargo.toml        固定依赖、release 优化配置
    Cargo.lock        离线构建锁文件
    src/
      blur.rs         纯 Rust 零边界 ROI 高斯近似模糊
      engine.rs       纯 Rust 核心阴影引擎（无协议/JSON/i18n 依赖）
      manifest.rs     API 2 manifest 与 flat 参数解码
      lang.rs         mos-suite.json 多路径中英文切换
      i18n.json       完整中英文文案
      main.rs         Helper Protocol v1 协议壳
  tools/
    test_helper.py    协议、i18n、四模式、性能与 EffectCraft CLI 端到端测试
  tests/out/          样例 PNG 输出（已 gitignore）
```

## 构建与验证

```bash
# 单元测试（离线）
cargo test --manifest-path helper/Cargo.toml --offline

# Release 构建（离线）
cargo build --release --manifest-path helper/Cargo.toml --offline

# 复制产物到 dist/
mkdir -p dist && cp helper/target/release/effectcraft-helper-mos-shadowstudio dist/ && chmod +x dist/effectcraft-helper-mos-shadowstudio

# 协议 / 渲染 / 1080p 性能 / EffectCraft CLI 端到端测试
python3 tools/test_helper.py dist/effectcraft-helper-mos-shadowstudio
```
