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
| 重复解析 | 统一 `ParsedSvg` 缓存：`is_svg_src`/视觉图/ID 图共享同一次字节解码 + usvg 解析 + 原始字节；负缓存坏图；每表 256 项上限防无界增长 | `svg_pick.rs::parsed_svg` |
| pointer-events | usvg 树不保留该属性，用 roxmltree 从原始 SVG 提取 `id → pointer-events`；`none` 穿透、`fill`/`stroke` 收窄命中维度、`visible*` 结合可见性 | `svg_pick.rs::extract_pointer_events` |
| image 命中兜底 | image 按显示区域生成 bbox 命中盒；usvg 把 x/y/w/h 折叠进 transform，故用 transform 作用于单位矩形（非用 `abs_bounding_box`，后者是按原始像素尺寸的放大） | `svg_pick.rs::collect_paths_inner` |
| 文字精确命中 | `<text>` 经 usvg layout+flatten 成真实 glyph path，逐个按字形轮廓命中（非 bbox 填充，字间隙穿透）；变换 = `text.abs_transform()` × flat path 的 `abs_transform()`，与 resvg 渲染同构 | `svg_pick.rs::collect_flat_paths` |
| 字体库 | 进程级共享 `fontdb`（`load_system_fonts` + 精简环境路径兜底）注入 `Options.fontdb`；空字体库下 `<text>` 会 layout 失败、不进树 | `svg_pick.rs::svg_fontdb/svg_options` |
| 隐藏图元 | `visibility:hidden` 在 `visiblePainted` 默认语义下不命中；`display:none` 已被 usvg 过滤 | `svg_pick.rs::collect_paths_inner` |

命中层为独立 `DisplayList.svg_hits` 集合（不改动既有 hitbox 元组），并纳入 emit 缓存
（`NodeCmds.svg_hits`）保证子树缓存复用时拾取区不丢失。

## 四、依赖与体积

- `resvg`/`usvg` 0.45.1（内置 `tiny-skia 0.11.4`，与本库 tiny-skia 0.11 对齐）。
- 开启文字栈特性 `text / system-fonts / memmap-fonts`（关闭 `raster-images`，
  栅格图仍走本库既有 image 链路）：`<text>` 被 flatten 成真实 glyph path，视觉层正常
  绘制、命中层据此做精确轮廓拾取。实测静态库由 28.35 MiB 增至约 29.6 MiB（**+约 1.2 MiB / +4.3%**）；
  其中绝大多数来自核心 `text` 栈（`rustybuzz`/`fontdb`/`unicode-*`），
  再加 `system-fonts`/`memmap-fonts` 仅约 +9 KB。
- release 静态库约 29.8 MB（含既有 wgpu/glyphon；build.sh 剥离 LTO 段后实测 31.3 MB 归档）。

## 五、验证

- Rust 单测：`cargo test --lib`，单线程全绿。含：
  - `svg_pick` 19 项：内部/重叠 z 序/stroke-only/背景穿透、无 AA 插值与 alpha=255、
    **stroke 宽度随 dpr 缩放**、嵌套 group transform + 渐变 + 滤镜不污染 ID 图、
    非等比 viewBox、dasharray 虚实分段、**文字精确字形轮廓命中**（真实字体下验证）、
    **文字嵌套 group transform 对齐**、**文字 pointer-events=none 穿透**、
    **文字 visibility=hidden 不命中**、共享解析缓存（`Arc::ptr_eq`）、坏图负缓存、
    pointer-events `none`/`fill`/`stroke`、`visibility:hidden` 穿透、image bbox 兜底命中。
    全量 304 passed / 0 failed（单线程；canvas_bitmap 并发 flaky 与本次无关）。
  - `svg_img_hit_uses_id_buffer_and_object_fit_inverse` 场景端到端。
- Go 桥接：`TestInputEventSVGPathID` 验证 wire → SyntheticEvent 映射。
- C ABI 端到端：`svg_pick_e2e_test.go` 走 `gx_native_hit`，4 个图元坐标命中正确 path_id、2 个背景坐标穿透。
- 可运行 Demo：`go/cmd/svgpick/`（Xvfb 真机点击验证，底部回显 `命中: <path id>`；
  点击环心/字间隙/背景正确穿透）。Demo 的 SVG 内含带 id 的 `<text id="word-svg">`，
  真机点击三个字母笔画均回显 `word-svg`（`/workspace/gx-svgpick-text-final.png`，
  stdout 3× `path_id=word-svg`），字母间隙/上方空白无命中。详见该目录 `README.md`。
- 原型真机：`svg-pick-poc/` + `/workspace/gx-svg-pick-realclick.png`（Xvfb 真机点击标注）。

## 六、pointer-events 语义

usvg 简化树会丢弃 `pointer-events`，故在解析缓存里保留原始 SVG 字节，用 roxmltree
提取每个带 `id` 元素的取值：

| 取值 | 命中行为 |
|---|---|
| `visiblePainted`（默认） | 可见且有 fill 或 stroke 时可点 |
| `none` | 完全不参与命中（穿透到下层） |
| `visible` | 可见即可点（不论是否绘制） |
| `painted` | 有绘制即可点（不论可见性） |
| `fill` / `stroke` | 仅 fill / stroke 区域可点 |
| `all` | 几何内全部可点（不论可见性） |

`visibleFill`/`visibleStroke` 当前归一到 `visiblePainted`（命中以图元整体为单位，
不区分 fill/stroke 子区域；stroke-only 图元按描边几何命中）。`visibility:hidden`
在默认语义下不命中，`display:none` 由 usvg 过滤。

## 七、边界与后续

- Web 端不参与：浏览器原生 `<svg>` 自带 DOM 事件，零成本且天然精确。
- 当前覆盖的图元：`path`（fill / stroke-only，含渐变、透明度、滤镜、dasharray）、
  `rect`（fill）、`image`（显示区域 bbox 兜底）与 `text`（flatten 后逐 glyph 精确轮廓命中）。
  文字依赖字体库：空 `fontdb` 下 `<text>` 会 layout 失败、不进树（既不可见也无命中），
  故由 `svg_fontdb()` 进程级加载系统字体 + 路径兜底，视觉图与 ID 图共用同一字体库。
  字形轮廓随字体而异，测试在真实字体下验证命中/穿透，并在无字体环境下自动跳过精确断言。
- stroke 宽度在**等比变换**下精确随缩放；非等比变换下 tiny-skia 取近似宽度，
  与视觉图可能有亚像素偏差（不影响图元内部命中）。
- image bbox 对无旋转/斜切精确；有旋转时用变换后单位矩形的轴对齐包围盒作近似。
- ID 图按 `dpr=1` 构建，视觉图按窗口 dpr 栅格化再由 GPU 放大；两者经同一
  `object-fit` 逆映射对齐，命中口径一致。
