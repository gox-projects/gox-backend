# SVG 元素精确点击 Demo

演示 resvg 栅格化 + 离屏 ID 颜色缓冲对**不规则 SVG 图元**的像素级点击。

## 运行

```bash
cd gox-backend/rust/go
go run ./cmd/svgpick
```

打开窗口后点击图中的红橙色块、蓝色块或黄色圆环，窗口底部的青绿色文字会回显被点中的 `<path id>`（如 `命中: blob-b`）。点击环心空洞或空白处不命中（穿透）。

> 需要图形显示环境；无头环境可用 `Xvfb :99 -screen 0 1280x800x24` 后 `DISPLAY=:99 go run ./cmd/svgpick`。

## 关键点

1. **视觉层**：`src` 是 `data:image/svg+xml;base64,...`，Rust 侧 `image::load` 自动识别 SVG 并用 resvg 栅格化，走既有 `img → 纹理 → object-fit → 缓存` 链路。渐变（`fill="url(#grad)"`）、透明度（`fill-opacity`）、描边（`stroke-width`）全部保留。
2. **命中层**：`<img>` 带 `onClick`，Rust 侧为该节点登记 ID 图；点击时把坐标经 `object-fit` 逆映射读像素，反查 `path id`，经事件链回填到 `e.Synthetic.Data["pathId"]`。
3. **业务读取**：handler 里用 `e.Synthetic.Data["pathId"].(string)` 取被点图元 id。背景/空洞点击不会带该字段。

## 为什么要手动派发

`Window.SetDispatcher` 会**替换**默认事件派发链。真实应用一般不用它（走 `NativeInputDriver`，会自动 `probe.DispatchDeepest`）。本 demo 为了打印底层 wire，用了自定义 dispatcher，因此需要手动把 click 事件经 `probe.DispatchDeepest` 派发给 SVG 节点的 handler——否则界面不回显。

另注：wire 里的 `ev.NodeID` 是 GRX 渲染索引，不等于场景树 `scene.NodeID`，不能据此查找节点；本 demo 直接按“带 onClick 的 img”定位 SVG 节点。

## 端到端验证

离线 C ABI 链路（`场景序列化 → gx_native_hit → ID 拾取 → wire → PathID`）由包测试覆盖：

```bash
cd gox-backend/rust/go
go test -run TestSVGPick -v .
```

覆盖：blob-a/blob-b 内部、重叠区命中 z 序上层、环线命中、环心空洞与背景穿透。
