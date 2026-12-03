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
