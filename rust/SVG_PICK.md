# SVG 栅格化 + 元素精确点击（正式集成）

> 视觉与命中分层解耦：**resvg 只管画**（渐变/滤镜/描边/textPath 全开箱即用），
> **离屏 ID 颜色缓冲管精确点击**（不规则 path 的像素级命中）。原型验证见 `svg-pick-poc/`，
> 本文件为主渲染库 `gxbackend_rust` 的正式接入说明。

## 一、用法

`<img>` 的 `src` 指向 SVG 即自动启用（data URI / 内联 `<svg>` / 本地 `.svg` 路径）：

```jsx
<img
  src="data:image/svg+xml;base64,..."
  width="480" height="320" object-fit="fill"
  onClick={(e) => {
    const pathId = e.pathId;   // 被点中的 <path id>，如 "blob-a"
    // ...业务处理
  }}
/>
```

- 视觉：resvg 按 dpr=1 栅格化成 Pixmap，走既有 `img → ensure_tex → f.tex` 纹理链路；
  `object-fit`（fill/contain/cover）、GPU 缩放放大、缓存全部复用现成机制。
- 命中：点落在 SVG 图元上时，`InputEvent.path_id` 携带该图元的 `id`，业务 handler 用
  `e.pathId` 区分。点背景/空洞时按正常未命中处理（可穿透到下层节点）。

## 二、事件字段

| 层 | 字段 |
|---|---|
| Rust `protocol::InputEvent` | `path_id: String`（`#[serde(default)]`，snake_case wire） |
| Go wire `inputEvent` | `PathID string `json:"path_id"` |
| Go 公开 `InputEvent` | `PathID string` |
| 业务 `SyntheticEvent` | `Data["pathId"]`（无 gox-core 新增常量，直接字符串 key） |

未命中 SVG 图元的普通 click 不带该字段，零污染。

## 三、实现要点（对应调研报告「必须避开的坑」）

| 坑 | 处理 | 代码 |
|---|---|---|
| 抗锯齿产生插值色 | ID 图 `Paint{anti_alias:false}`，边缘不混色 | `svg_pick.rs::build` |
| 预乘 alpha 污染 | ID 图全程 alpha=255，读回值即原色 | `svg_pick.rs::build` |
| 渐变/滤镜/透明度 | ID 图只取几何+唯一纯色，不受 paint 影响 | `svg_pick.rs::collect_paths` |
| stroke-only 图元 | 有 stroke 无 fill 时用描边几何生成 ID | `svg_pick.rs::collect_paths` |
| 视觉/命中坐标错位 | 两者共用 src+dpr=1 + 同一 `fit_rect`；命中用其逆映射 | `paint.rs::DisplayList::hit_svg` |
| 重叠 z 序 | 按 SVG 绘制顺序写 ID 图，后画覆盖先画 | `svg_pick.rs::build` |
| stroke 随变换缩放 | 保留局部 path，把 `dpr × abs_transform` 传给 `fill_path/stroke_path` 的 transform 参数，描边宽度随缩放放大（非等比 viewBox / scale 下与视觉图一致） | `svg_pick.rs::build_from_tree` |
| 缓存失效 | resvg 视觉图与 ID 图各按 `(src,dpr)` 缓存，src 变化自动换 key | `svg_pick.rs` |
| 重复解析 | 统一 `ParsedSvg` 缓存：`is_svg_src`/视觉图/ID 图共享同一次字节解码 + usvg 解析；负缓存坏图；每表 256 项上限防无界增长 | `svg_pick.rs::parsed_svg` |

命中层为独立 `DisplayList.svg_hits` 集合（不改动既有 hitbox 元组），并纳入 emit 缓存
（`NodeCmds.svg_hits`）保证子树缓存复用时拾取区不丢失。

## 四、依赖与体积

- `resvg`/`usvg` 0.45.1（内置 `tiny-skia 0.11.4`，与本库 tiny-skia 0.11 对齐）。
- 关闭 usvg/resvg 默认特性（text / system-fonts / memmap-fonts / raster-images），
  压缩静态库体积；SVG `<text>` 图元不生成独立命中盒（几何仍由 resvg 渲染）。
- release 静态库约 29 MB（含既有 wgpu/glyphon）。

## 五、验证

- Rust 单测：`cargo test --lib`，单线程全绿。含：
  - `svg_pick` 11 项：内部/重叠 z 序/stroke-only/背景穿透、无 AA 插值与 alpha=255、
    **stroke 宽度随 dpr 缩放**、嵌套 group transform + 渐变 + 滤镜不污染 ID 图、
    非等比 viewBox、dasharray 虚实分段、text/image 不生成命中盒、
    共享解析缓存（`Arc::ptr_eq`）、坏图负缓存。
  - `svg_img_hit_uses_id_buffer_and_object_fit_inverse` 场景端到端。
- Go 桥接：`TestInputEventSVGPathID` 验证 wire → SyntheticEvent 映射。
- C ABI 端到端：`svg_pick_e2e_test.go` 走 `gx_native_hit`，4 个图元坐标命中正确 path_id、2 个背景坐标穿透。
- 可运行 Demo：`go/cmd/svgpick/`（Xvfb 真机点击验证，底部回显 `命中: <path id>`；
  点击环心/背景正确穿透）。详见该目录 `README.md`。
- 原型真机：`svg-pick-poc/` + `/workspace/gx-svg-pick-realclick.png`（Xvfb 真机点击标注）。

## 六、边界与后续

- Web 端不参与：浏览器原生 `<svg>` 自带 DOM 事件，零成本且天然精确。
- 当前覆盖的图元：`path`（fill / stroke-only，含渐变、透明度、滤镜、dasharray）与
  `rect`。`text`/`image` 图元不生成独立命中盒（几何仍由 resvg 渲染），可按 bbox 兜底扩展。
- stroke 宽度在**等比变换**下精确随缩放；非等比变换下 tiny-skia 取近似宽度，
  与视觉图可能有亚像素偏差（不影响图元内部命中）。
- ID 图按 `dpr=1` 构建，视觉图按窗口 dpr 栅格化再由 GPU 放大；两者经同一
  `object-fit` 逆映射对齐，命中口径一致。
- `pointer-events` 精细语义未做（当前 SVG 图元整体可点，背景穿透）。
