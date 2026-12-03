// inspectdemo 演示 inspector 联动：运行中的 GoX 应用内置蒙层图层，
// gxinspect 连上来点元素时，应用在真实画面里高亮该元素。
//
// 用法：
//
//	GX_INSPECT=1 go run ./cmd/inspectdemo     # 启动应用并开启调试桥（打印地址）
//	goxinspect --live                          # 另一个终端：连应用、点元素画蒙层
//	# 关掉 gxinspect → 应用侧蒙层自动消失
//
// 不设 GX_INSPECT 时是普通应用：零调试开销、无端口、无 goroutine。
package main

import (
	"fmt"
	"os"
	"time"

	rb "github.com/gox-projects/gox-backend/rust/go"
	"github.com/gox-projects/gox-backend/rust/go/inspectbridge"
	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// appendBlock 内联一个色块节点到 Ops 流（gx-name 便于 inspector 树里辨认）。
func appendBlock(ops []scene.Op, name, bg, label string) []scene.Op {
	return append(ops,
		scene.Op{Code: scene.OpElem, Arg: "div"},
		scene.Op{Code: scene.OpAttr, Key: "gx-name", Arg: name},
		scene.Op{Code: scene.OpAttr, Key: "width", Arg: "180"},
		scene.Op{Code: scene.OpAttr, Key: "height", Arg: "90"},
		scene.Op{Code: scene.OpAttr, Key: "bg", Arg: bg},
		scene.Op{Code: scene.OpAttr, Key: "border-radius", Arg: "10"},
		scene.Op{Code: scene.OpAttr, Key: "display", Arg: "flex"},
		scene.Op{Code: scene.OpAttr, Key: "align-items", Arg: "center"},
		scene.Op{Code: scene.OpAttr, Key: "justify-content", Arg: "center"},
		scene.Op{Code: scene.OpAttr, Key: "font-size", Arg: "16"},
		scene.Op{Code: scene.OpAttr, Key: "color", Arg: "#ffffff"},
		scene.Op{Code: scene.OpChildText, Arg: label},
		scene.Op{Code: scene.OpClose},
	)
}

func build() *scene.Instance {
	ops := []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "width", Arg: "640"},
		{Code: scene.OpAttr, Key: "height", Arg: "480"},
		{Code: scene.OpAttr, Key: "bg", Arg: "#0f172a"},
		{Code: scene.OpAttr, Key: "flex-direction", Arg: "column"},
		{Code: scene.OpAttr, Key: "padding", Arg: "28"},
		{Code: scene.OpAttr, Key: "gap", Arg: "18"},
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "font-size", Arg: "20"},
		{Code: scene.OpAttr, Key: "color", Arg: "#e2e8f0"},
		{Code: scene.OpChildText, Arg: "Inspector 联动演示 — 打开 gxinspect --live 点元素"},
		{Code: scene.OpClose},
		// 第一行：两个色块
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "flex-direction", Arg: "row"},
		{Code: scene.OpAttr, Key: "gap", Arg: "20"},
	}
	ops = appendBlock(ops, "card-red", "#f43f5e", "卡片 A")
	ops = appendBlock(ops, "card-green", "#22c55e", "卡片 B")
	ops = append(ops,
		scene.Op{Code: scene.OpClose}, // 关第一行
		scene.Op{Code: scene.OpElem, Arg: "div"},
		scene.Op{Code: scene.OpAttr, Key: "flex-direction", Arg: "row"},
		scene.Op{Code: scene.OpAttr, Key: "gap", Arg: "20"},
	)
	ops = appendBlock(ops, "card-amber", "#eab308", "卡片 C")
	ops = append(ops,
		scene.Op{Code: scene.OpClose}, // 关第二行
		scene.Op{Code: scene.OpClose}, // 关根
	)
	return scene.Render(scene.Template{Ops: ops})
}

func main() {
	backend := rb.NewBackend()
	handle := app.Use(backend)
	a, err := handle.Render(func() any { return build() },
		app.WindowConfig{Title: "Inspector Demo", Width: 640, Height: 480})
	if err != nil {
		fmt.Fprintln(os.Stderr, "打开窗口失败:", err)
		os.Exit(1)
	}
	defer handle.Close()
	win := handle.WindowOf(a).(*rb.Window)
	win.BindApp(a)

	// 按需启用调试桥：仅 GX_INSPECT=1 时才有端口/goroutine。
	if os.Getenv("GX_INSPECT") == "1" {
		srv, addr, err := inspectbridge.Start(win, inspectbridge.Options{})
		if err != nil {
			fmt.Fprintln(os.Stderr, "启动 inspector 调试桥失败:", err)
		} else {
			defer srv.Close()
			fmt.Printf("[inspectdemo] inspector 调试桥已启动: %s\n", addr)
			fmt.Printf("[inspectdemo] 发现文件: %s\n", srv.AddrFile())
			fmt.Println("[inspectdemo] 现在运行 gxinspect --live，点元素即可在真实画面高亮")

			// 模拟应用周期性打日志，供 inspector Console 实时展示。
			inspectbridge.LogSrc("info", "inspectdemo 启动完成，调试桥就绪", "demo")
			go func() {
				msgs := []struct{ lv, msg string }{
					{"log", "render frame #120 · 6 nodes, 0 dirty"},
					{"info", "用户点击了 卡片 A (nid=4)"},
					{"warn", "纹理缓存接近上限 (87%)"},
					{"debug", "layout pass: 1.2ms · paint pass: 0.4ms"},
				}
				t := time.NewTicker(2500 * time.Millisecond)
				defer t.Stop()
				i := 0
				for range t.C {
					m := msgs[i%len(msgs)]
					inspectbridge.LogSrc(m.lv, m.msg, "demo")
					i++
				}
			}()
		}
	}

	if err := handle.Run(); err != nil {
		fmt.Fprintln(os.Stderr, "运行失败:", err)
		os.Exit(1)
	}
}
