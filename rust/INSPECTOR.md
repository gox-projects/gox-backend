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

## 改动点

| 层 | 文件 | 作用 |
|---|---|---|
| 蒙层几何（纯函数） | `rust/src/inspector_overlay.rs` | 环形暗化挖空 / 描边 / 角标 / 标签定位 + 命中测试，7 个单测 |
| 渲染注入 | `rust/src/render.rs` | `Renderer` 存 inspector 节点 id；`prepare()` 布局后延迟解析 rect，追加蒙层图元 |
| C ABI | `rust/src/lib.rs` | `gx_window_inspector_set/clear`；离屏验证 `gx_offscreen_render_inspector` |
| Go 封装 | `go/ffi.go`、`go/window.go` | `Window.SetInspector/ClearInspector`、`OffscreenRenderInspector` |
| 调试桥 | `go/inspectbridge/bridge.go` | 本地 TCP JSON 行协议，连接断开自动清蒙层，`Discover()` |
| 示例 / 验证 | `go/cmd/inspectdemo`、`go/cmd/inspectverify`、`tests/e2e_inspector.sh` | 可运行示例 + 像素验证 + 端到端 |

## 协议（本地 TCP，JSON 行）

客户端 → 应用：`ping` / `boxes`（取全部节点盒含 nid+坐标）/ `select {node}` / `clear`。
应用 → 客户端：`{"ok":true,...}`。断连即清蒙层。

## 验证

```bash
bash tests/e2e_inspector.sh
```

一键跑通三段：① 离屏渲染像素断言（选中区透亮、其余压暗、橙角标）；② Xvfb 真实窗口下 inspectdemo + gxinspect --live，点选后画面出蒙层（像素 diff）；③ 关掉 inspector 后蒙层自动消失（像素 diff）。
