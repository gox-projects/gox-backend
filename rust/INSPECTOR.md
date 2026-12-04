# Inspector 联动蒙层（Rust 桌面后端）

运行中的 GoX 应用在**渲染后端内部**内置一个元素检查蒙层图层，与 `gxinspect` 检查器联动：检查器里点元素 → 应用在真实画面里高亮该元素；检查器关掉 → 蒙层自动消失。

这与"外部系统级透明窗口"方案不同：蒙层是应用自己画的一帧图元，坐标取自运行时场景树的实时显示盒，**天然对齐 DPI / 缩放 / 布局回流**，窗口移动遮挡都不用管，也不依赖系统 compositor。

## 完整链路

```
gxinspect --live (浏览器页面)
    │ 点元素 → HTTP /api/select?node=<id>
    ▼
gxinspect 本地服务 (gxcap, Rust) ──TCP JSON 行──▶ inspectbridge (应用内嵌, Go)
                                                      │ SetInspector(id)
                                                      ▼
                                          Renderer (Rust 后端)
                                          prepare() 末尾追加蒙层图元
                                          ├─ 环形暗化（四块矩形挖空选中区）
                                          ├─ 高亮描边 + 四角标
                                          └─ 标签条 div#id W×H
```

连接断开（检查器关闭）→ bridge 自动 `ClearInspector()` → 下一帧起无蒙层图元 → 蒙层消失。

## 按需启用（零开销）

调试桥**只在应用显式开启时启动**——普通打包/发布路径不引用、无端口、无 goroutine。

```go
// 应用启动时（示例见 go/cmd/inspectdemo/main.go）
if os.Getenv("GX_INSPECT") == "1" {
    srv, addr, err := inspectbridge.Start(win, inspectbridge.Options{})
    defer srv.Close()
    fmt.Println("inspector 调试桥:", addr, "发现文件:", srv.AddrFile())
}
```

发现文件写在 `$XDG_RUNTIME_DIR/gox-inspect-<pid>.addr`（或 `~/.gox/inspect-<pid>.addr`），`gxinspect --live` 自动扫描发现。

## 用法

```bash
# 终端 1：启动应用（开启调试桥）
GX_INSPECT=1 go run ./go/cmd/inspectdemo

# 终端 2：启动检查器，自动连应用
goxinspect --live
# 或指定地址：goxinspect --live --agent 127.0.0.1:xxxx
# 查看可检查应用：goxinspect --list-agents
```

在检查器页面点任意元素，运行中的应用画面上即刻出现蒙层；关掉检查器页面/进程，蒙层自动消失。

## Console：应用日志零改动进检查器

检查器的「控制台」tab 实时显示运行应用的日志。做到**业务代码零改动**：应用照常 `fmt.Println` / `print`，日志自动进来。

### 原理（两层）

1. **stdout/stderr 捕获**：调试桥启动时接管标准输出，每行一边回显终端、一边镜像进 Console（来源 `stdout`/`stderr`）。所以 `fmt.Print*` 天然进 Console。
2. **编译期 print 改写**：Go 内置 `print`/`println` 直写 fd 2，捕获不到。用 `gxprintfix` 在构建前把源码里的普通打印调用改成统一入口 `gxos.Print*`，于是内置 print 也走 stdout、能被捕获。

### gxprintfix（编译期改写工具）

```bash
# 安装 CLI
go build -o gxprintfix ./go/cmd/gxprintfix

# 预览（dry-run，默认）
gxprintfix ./your-app

# 写回（-w）；目录递归，可排除文件
gxprintfix -w ./your-app
gxprintfix -w -exclude _test.go ./your-app
```

改写规则（被同名声明遮蔽的调用不误改）：

| 原写法 | 改写为 |
|---|---|
| `fmt.Println(x)` | `gxos.Println(x)` |
| `fmt.Printf(f,..)` | `gxos.Printf(f,..)` |
| `fmt.Print(x)` | `gxos.Print(x)` |
| `print(x)` | `gxos.Print(x)` |
| `println(x)` | `gxos.Println(x)` |

工具自动移除不再使用的 `fmt` import、注入 `gxos` import（已存在则不重复），保持 gofmt 规范。

### gxos（统一打印入口）

`github.com/gox-projects/gox-backend/rust/go/gxos` 提供 `Print/Println/Printf`：

- **默认（普通发布版）**：直接调原来的 `fmt.Print*`，终端所见与原来一致，零额外开销、不依赖 inspectbridge。
- **inspector 模式**：调试桥已接管 stdout，打印内容自动进 Console；传给它的结构化对象（struct/map/slice）自动序列化为 JSON 并独占一行，**在 Console 里可直接展开成树**（Chrome DevTools 风格，类型配色 + 嵌套）。

```go
import "github.com/gox-projects/gox-backend/rust/go/gxos"

gxos.Println("订单已提交")                    // 普通文本
gxos.Print(order)                            // 对象 → JSON，Console 可展开
gxos.Println(map[string]any{"fps": 60, "ok": true})
```

### 集成到构建

对 GX 项目，在 `gox dist` 产物上跑（GX 源码 `fmt.println` 会被编译成 `fmt.Println`）：

```bash
gox dist . -out ./dist -check
gxprintfix -w ./dist          # 改写产物里的打印，源码保持纯净
```

对纯 Go 应用，在 `go build` 前跑 `gxprintfix -w ./...`，或放进 `go generate` / Makefile。无需改写时不跑即可，工具是纯增量、可重复执行（幂等）。

> 小提示：不想改写内置 print 时加 `-skip-builtin`；只想改内置 print 时加 `-skip-fmt`。

## 调试能力（第一梯队）

调试桥启动时（`GX_INSPECT=1`）默认开启三项能力，业务代码零改动，关闭桥时自动注销：

### 1. 盒模型 / 布局可视化

- 选中元素时，真实窗口的蒙层在选中区内叠加 Chrome 风格分层色块：由外到内 margin(橙) / border(黄) / padding(绿) / content(青)。
- 属性面板新增「盒模型 · Box Model」区，嵌套色块展示四边数值（上/右/下/左）与 content 尺寸。
- 数据来源：渲染端 `paint.rs` 在布局时从 taffy 取 padding/border 绝对像素、从 props 解析 margin，经 `debug_boxes_json` → 调试桥 → 快照 → 前端。无盒模型的节点显示「无内外边距 / 边框」。

### 2. 事件流监控

- click / pointer_down/up / key / wheel / focus / input 等事件结构化成 JSON 送进 Console（`level=event`），可像对象一样展开。
- 过滤条新增 `event` 按钮。高频 `pointer_move` / `measured` 不记录，避免刷屏。
- 实现：`Window.SetEventHook` 在 `postEvent` 入口非阻塞调用；默认 nil 零开销，仅调试桥注入。

### 3. 异常 / panic 捕获

- 窗口级 panic（poll/task/go 阶段，app 已 recover 隔离）与 cgo 回调内 panic（穿越 cgo 边界本会 fatal，已就地 recover）都送进 Console：红色 `level=error`、`src=panic`，附完整堆栈（`white-space:pre-wrap` 多行显示）。
- 实现：`app.SetGlobalFaultHandler` 全局旁路钩子 + `rb.SetBridgePanicHook`；不侵入 `Use`/`NewHost` 调用链，普通发布路径零开销。

> 三项能力均可在 `inspectbridge.Options` 用 `NoWatchEvents` / `NoWatchPanics` 单独关闭（如事件太多要降噪）。

## 调试能力（第二梯队 · 性能面板）

Inspector 第三个 tab「性能」实时展示帧数据：大号 FPS、CPU 帧耗时（均值/峰值）、
图元数、帧间隔、逐帧明细表 + 双曲线图（CPU ms / 帧间隔 ms）。

**零开销设计**（实测数据见下）：
- 采样器 `perf::Recorder` 仅 `GX_INSPECT=1` 时构造（`from_env`）；发布路径为
  `None`，`prepare()` 热路径只多一次 `is_none()` 判断（~1ns）。
- **旁路采样**：只在 `Renderer::prepare()` 末尾读帧数据（CPU 耗时 / 图元数 /
  文本数 / 是否重建），写环形缓冲（120 帧，写满覆盖最旧），不碰场景树、
  不触发重绘——静止窗口依旧「无脏停绘」，采样绝不制造帧。
- 前端按需拉取：性能 tab 激活时每 700ms 走 `/api/perf` 增量读，不开启 tab 不渲染曲线。

**采集指标**：
| 指标 | 来源 | 说明 |
|---|---|---|
| CPU 帧耗时 | `prepare()` 首尾 `Instant` | 布局 + GpuFrame 构建 + 文本整形 |
| 帧间隔 / FPS | 相邻帧 `prepare()` 入口时间差 | 1000/间隔；静止帧不计入均值 |
| 绘制图元数 | `GpuFrame.prims.len()` | 近似 draw call |
| 文本数 | `FrameText.specs.len()` | 本帧文本 buffer 数 |
| 是否重建 | `need_rebuild` | false = 静止帧沿用上一帧 |

**怎么用**：`GX_INSPECT=1 GX_DEMO_ANIM=1 go run ./cmd/inspectdemo`
（demo 卡片 B 持续 blink 驱动重绘，否则静止窗口无帧可采），`gxinspect --live`
打开后点「性能」tab。协议新增 `{"cmd":"perf","limit":N}` 与 HTTP `/api/perf?limit=N`。

> 真实采样参考（demo 简单场景）：FPS 57、CPU 均值 0.14ms / 峰值 0.23ms、
> 4 图元 / 4 文本、帧序号连续。性能面板本身开销 < 0.001%（每帧两次 Instant ~50ns）。

## 调试能力（重绘闪烁 · Paint Flashing）

性能面板顶部的「重绘闪烁」开关：打开后，**发生重绘的节点会在真实应用窗口里闪绿并淡出**，
一眼看出「哪块区域在持续重绘、是被什么动画/定时器驱动的」——对应浏览器 DevTools 的
Paint flashing。

**重绘来源（重建帧里 diff 采集，三类）**：
| 来源 | 采集方式 |
|---|---|
| 几何变化 | `node_boxes` 里 nid 的 rect 相对上一帧位移/缩放，或新增/消失 |
| 内容变化 | `texts` 里文本签名（文本+字号+颜色）相对上一帧变化 |
| 活跃动画 | `Animator` 本帧采样的 transition / 声明式 animation 节点（opacity 动画不改 box，靠此路采集） |

**零开销设计**：
- 追踪器 `repaint::Tracker` 仅 `GX_INSPECT=1` 时构造（发布路径 `None`）；即便构造，内部
  `enabled` 默认 false，前端不开开关则 diff 完全跳过。
- diff 只读本帧 DisplayList 与 Animator 的活跃 nid 集合，不触碰场景树、不改布局。
- **self-limiting**：闪烁块寿命 600ms，淡出期间才请求几帧；结束后自动回到「无脏不绘制」，
  不引入常驻重绘。检查器断开连接时 Go 侧自动关闭开关，无残留。

**怎么用**：`GX_INSPECT=1 GX_DEMO_ANIM=1 go run ./cmd/inspectdemo`，`gxinspect --live`
打开后点「性能」tab，打开「重绘闪烁」开关——卡片 B 的 blink 动画会持续闪绿。
协议新增 `{"cmd":"repaint","on":true|false}` 与 HTTP `/api/repaint?on=1|0`。

## 调试能力（实时属性编辑）

属性面板里**点击属性值即可直接编辑**，回车生效、Esc 取消——改 `bg`/`width`/`color`
等属性立即在真实应用窗口重绘生效，不用改代码重启。Inspector 从「只读观察」升级为
「可交互调试」（仅 LIVE 模式可编辑；快照模式只读）。

**覆盖层设计**（为什么不直接改场景树）：
- 场景树由 Go 每帧 `apply_frame` 全量/增量注入，直接改节点 props 会被下一帧冲掉。
- `Renderer` 维护独立覆盖表 `nid → {属性→值}`，每次 `prepare()` 在**动画之后、
  group_opacity 之前**精准打到编辑节点的临时树（`find_nid_mut` 按 nid 定位，未编辑
  节点零成本），delta 帧也冲不掉，改属性立即触发重绘。
- `debug_boxes_json` 的 props 合并覆盖后的生效值， boxes / props 命令读回即所见即所得。
- **撤销**：`clearprop` 恢复单属性、`clearallprops` 全清；Inspector 断连自动全清，
  不留残留编辑。属性编辑按 nid 存，overrides 为空时热路径只一次 `is_empty()` 判断。

**怎么用**：`GX_INSPECT=1 go run ./cmd/inspectdemo`，`gxinspect --live` 点任意节点，
在「属性」面板点属性值（如 bg 的 `#f43f5e`）输入新值回车——应用窗口该节点立即变色。
协议新增：
`{"cmd":"props","node":"6"}` / `{"cmd":"setprop","node":"6","key":"bg","value":"#f00"}` /
`{"cmd":"clearprop",...}` / `{"cmd":"clearallprops"}`；HTTP 对应 `/api/props?node=` /
`/api/setprop?node=&key=&value=` / `/api/clearprop` / `/api/clearallprops`。

## 调试能力（内存面板）

「内存」tab 展示**进程 RSS 趋势 + 场景树节点数 + Go 堆快照**，定位内存增长/泄漏：
- 顶部大号 RSS（MB）+ 窗口内峰值 / 增量 / 采样点数
- 四指标卡：进程 RSS、Go 堆分配、场景节点数、GC 次数
- 双曲线：RSS（MB）与节点数（各自归一化）；Go runtime 堆九宫格（heap alloc/sys/idle/inuse、stack、sys、累计分配、GC、Goroutine）
- 逐样本明细表（时刻 / RSS / 节点数）

**数据源与零开销契约**（回应「正常运行时零影响」的诉求）：
- **RSS**：Linux 读 `/proc/self/status` 的 `VmRSS:`（kB）；不支持的平台返回 0，面板显示「--」而非伪造数据。
- **节点数**：递归统计 `Renderer.scene` 常驻镜像树（`SceneNode::count_nodes`）。
- **Go 堆**：`runtime.ReadMemStats`，仅查询时 STW 一次（~1s 一次），发布路径零调用。
- **默认关闭**：采样器 `Recorder::from_env()` 只在 `GX_INSPECT=1` 时构造 `Some`；发布路径为 `None`，连环形缓冲都不分配。`prepare()` 热路径只做一次 `is_some` 短路。
- **500ms 节流**：每 500ms 最多采一次，读 /proc + 遍历树都不进每帧热路径；静止窗口未到期帧只一次时间戳比较（~几 ns），且不制造任何重绘帧。
- **双触发采样**：帧驱动（`prepare()`，重绘中的应用）+ 查询驱动（`gx_window_mem_info` 导出前补采）——后者解决「静止窗口不重绘 → prepare 不跑 → 面板无数据」，前端每 1s 轮询即能积累样本。
- **固定内存**：环形缓冲 120 样本（≈60s 窗口），写满覆盖最旧，无内存增长。

**怎么用**：`GX_INSPECT=1 go run ./cmd/inspectdemo`，`gxinspect --live` 点「内存」tab。
协议新增 `{"cmd":"mem","limit":N}`（返回 `{"enabled":bool,"summary":{rss_kb,rss_peak_kb,rss_delta_kb,nodes,...},"samples":[{seq,t_ms,rss_kb,nodes}],"go":{heap_alloc_mb,num_gc,...}}`）；HTTP `/api/mem?limit=N`。

> 实测参考（demo 简单场景）：RSS 125MB、节点 12、Go 堆 1.97MB、GC 0、Goroutine 7。
> 采样本身开销：非采样帧 ~几 ns（due 比较），采样帧读一次 /proc + 遍历一次场景树（500ms 一次）。

## 改动点

| 层 | 文件 | 作用 |
|---|---|---|
| 蒙层几何（纯函数） | `rust/src/inspector_overlay.rs` | 环形暗化挖空 / 描边 / 角标 / 标签定位 + 命中测试，7 个单测 |
| 渲染注入 | `rust/src/render.rs` | `Renderer` 存 inspector 节点 id；`prepare()` 布局后延迟解析 rect，追加蒙层图元 |
| C ABI | `rust/src/lib.rs` | `gx_window_inspector_set/clear`；离屏验证 `gx_offscreen_render_inspector` |
| Go 封装 | `go/ffi.go`、`go/window.go` | `Window.SetInspector/ClearInspector`、`OffscreenRenderInspector` |
| 调试桥 | `go/inspectbridge/bridge.go` | 本地 TCP JSON 行协议，连接断开自动清蒙层，`Discover()`；注入事件/panic 钩子 |
| 盒模型采集 | `rust/src/paint.rs`、`rust/src/render.rs` | `node_box_models` 并行采集 padding/border/margin；`debug_boxes_json` 导出 |
| 事件钩子 | `go/window.go` | `Window.SetEventHook`，`postEvent` 入口非阻塞观察 |
| panic 钩子 | `go/ffi.go`、`gox-core/runtime/app/host.go` | cgo 回调就地 recover + 全局 fault hook，`Fault` 带 Stack |
| 性能采样 | `rust/src/perf.rs`、`rust/src/render.rs`、`rust/src/lib.rs` | 环形缓冲采样器；`prepare()` 旁路打点；`gx_window_perf_info` C ABI |
| 性能桥接 | `go/ffi.go`、`go/window.go`、`go/inspectbridge/bridge.go` | `DebugPerf()` + `perf` TCP 命令 |
| 重绘闪烁 | `rust/src/repaint.rs`、`rust/src/render.rs`、`rust/src/style.rs`、`rust/src/lib.rs` | 帧间 diff + 动画节点采集 → 绿色闪烁块淡出；`gx_window_repaint_flash` C ABI；7 个单测 |
| 重绘桥接 | `go/ffi.go`、`go/window.go`、`go/inspectbridge/bridge.go`、`gox-capture/rust/src/{bridge,inspect_server}.rs` | `SetRepaintFlash()` + `repaint` TCP 命令 + `/api/repaint`；断连自动关 |
| 属性覆盖层 | `rust/src/render.rs`、`rust/src/scene.rs`、`rust/src/lib.rs` | `prop_overrides` 覆盖表每帧打到临时树；`find_nid_mut` 精准定位；`gx_window_{node_props,set_prop,clear_prop,clear_all_props}` C ABI |
| 属性桥接 | `go/ffi.go`、`go/window.go`、`go/inspectbridge/bridge.go`、`gox-capture/rust/src/{bridge,inspect_server}.rs` | `NodeProps/SetNodeProp/ClearNodeProp` + props/setprop/clearprop TCP 命令 + `/api/*`；断连全清 |
| 内存面板 | `rust/src/mem.rs`、`rust/src/render.rs`、`rust/src/scene.rs`、`rust/src/lib.rs` | 500ms 节流环形缓冲采样 RSS+节点数；双触发（prepare + mem_info 补采）；`gx_window_mem_info` C ABI；6 个单测 |
| 内存桥接 | `go/ffi.go`、`go/window.go`、`go/inspectbridge/bridge.go`、`gox-capture/rust/src/{bridge,inspect_server}.rs` | `DebugMem()` + `mem` TCP 命令 + `/api/mem`；Go 侧 `runtime.ReadMemStats` 合并 |
| 前端 | `gox-capture/rust/web/inspector.html` | 盒模型 Computed 色块、`event` 过滤、多行堆栈、性能 tab + 双曲线 + 重绘闪烁开关 + 可编辑属性 + 内存 tab（RSS/节点双曲线 + Go 堆九宫格） |
| 示例 / 验证 | `go/cmd/inspectdemo`、`go/cmd/inspectverify`、`tests/e2e_inspector.sh` | 可运行示例 + 像素验证 + 端到端 |

## 协议（本地 TCP，JSON 行）

客户端 → 应用：`ping` / `boxes`（取全部节点盒含 nid+坐标+padding/border/margin 四边+props）/ `select {node}` / `clear` / `logs {since}`（增量日志）/ `perf {limit}`（最近 N 帧性能采样）/ `mem {limit}`（最近 N 个内存样本）/ `repaint {on}`（开关重绘闪烁）/ `props {node}`（读节点生效属性）/ `setprop {node,key,value}`（实时编辑）/ `clearprop {node,key}` / `clearallprops`。
应用 → 客户端：`{"ok":true,...}`；perf 返回 `{"enabled":bool,"summary":{fps,cpu_avg_ms,...},"frames":[{seq,cpu_ms,interval_ms,prims,texts,rebuilt}]}`；mem 返回 `{"enabled":bool,"summary":{rss_kb,rss_peak_kb,rss_delta_kb,nodes,...},"samples":[{seq,t_ms,rss_kb,nodes}],"go":{heap_alloc_mb,heap_sys_mb,num_gc,goroutines,...}}`；repaint 返回 `{"ok":true,"on":bool}`；props 返回 `{"ok":true,"node":..,"props":{..}}`。断连即清蒙层、关重绘闪烁、撤销全部属性编辑。

日志条目 `LogEntry`：`seq / level / msg / src / time`。level 取值 `log|info|warn|error|event|debug`；src 取值 `stdout|stderr|app|event|panic|inspect`。

## 验证

```bash
bash tests/e2e_inspector.sh
```

一键跑通三段：① 离屏渲染像素断言（选中区透亮、其余压暗、橙角标）；② Xvfb 真实窗口下 inspectdemo + gxinspect --live，点选后画面出蒙层（像素 diff）；③ 关掉 inspector 后蒙层自动消失（像素 diff）。

第一梯队（盒模型/事件流/panic）：`make test-inspect-debug` → `bash tests/e2e_inspect_debug.sh`。
第二梯队（性能面板）：`make test-inspect-perf` → `bash tests/e2e_inspect_perf.sh`，验证 TCP `perf` 命令 / HTTP `/api/perf` / 帧序号连续 / 前端三要素。
重绘闪烁：`make test-inspect-repaint` → `bash tests/e2e_inspect_repaint.sh`，验证 TCP `repaint` / HTTP `/api/repaint` 开关回显 / 闪烁开启下 perf 帧链路正常 / 前端开关 UI。
实时属性编辑：`make test-inspect-editprops` → `bash tests/e2e_inspect_editprops.sh`，验证 props 读取 / setprop 写回生效（含 boxes 同步）/ clearprop 恢复 / HTTP 转发 / 断连全清 / 前端可编辑 UI。
内存面板：`make test-inspect-mem` → `bash tests/e2e_inspect_mem.sh`，验证 TCP `mem` / HTTP `/api/mem` / RSS>0 / 节点数>0 / Go 堆字段齐全 / 样本序号连续 / 前端内存 tab；并验证非 live 模式返回 `enabled:false`（发布路径零开销）。Rust 侧另有 6 个 `mem::` 单测（节流、环形回绕时序、汇总）。
