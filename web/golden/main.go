//go:build js && wasm

// golden/main.go：浏览器视觉标杆渲染器。
//
// 职责：把 threeway 共享场景（GX props JSON）交给**真实的 Web 后端**渲染，
// 让 playwright 抓真实 Chromium 合成像素作为 golden PNG——用于验证 Skia/Rust
// 等其它后端是否与之视觉一致。
//
// 与手写 CSS 不同：这里走 web.Window.Draw → stylemap.cssValue/cssName → 真实 DOM，
// 因此标杆代表的是"Web 端实现"本身，而不是测试脚本臆造的 CSS。
//
// 协议（window 全局）：
//
//	__gxGoldenReady: bool   — wasm 初始化完成
//	window.renderGolden(sceneJSON) — 渲染一帧；sceneJSON 为 threeway 的 scene 对象
//	                           （kind/text/props/name/children，与 twNodeWeb 同构）。
package main

import (
	"encoding/json"
	"fmt"
	"syscall/js"

	web "github.com/gox-projects/gox-backend/web"
	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

type goldenNode struct {
	Kind     string            `json:"kind"`
	Text     string            `json:"text"`
	Props    map[string]string `json:"props"`
	Name     string            `json:"name"`
	Children []goldenNode      `json:"children"`
}

var idGen scene.NodeID

func buildNode(n goldenNode) *scene.Node {
	node := &scene.Node{}
	if n.Kind == "text" {
		node.Type = scene.NodeText
		node.Text = n.Text
	} else {
		node.Type = scene.NodeDiv
		// 保留真实标签：img（SVG src）、canvas（canvas-ops/cmds）等非 div
		// 节点必须维持 Kind，Web 后端才能走 <img>/<canvas> 原生渲染通道。
		// 早期版本一律建成 div 只服务 threeway 的 div/text 场景；扩展 SVG/
		// Canvas 标杆后必须保真，否则浏览器侧拿不到 SVG/Canvas 的真实像素。
		node.Kind = n.Kind
		if node.Kind == "" {
			node.Kind = "div"
		}
	}
	idGen++
	node.ID = idGen
	if len(n.Props) > 0 || n.Name != "" {
		node.Props = map[string]any{}
		for k, v := range n.Props {
			node.Props[k] = v
		}
		if n.Name != "" {
			node.Props["gx-name"] = n.Name
		}
	}
	for _, c := range n.Children {
		node.Children = append(node.Children, buildNode(c))
	}
	return node
}

func main() {
	w := web.MustOpen("#root")
	if err := w.Open(app.DefaultConfig()); err != nil {
		js.Global().Set("__gxGoldenError", err.Error())
		js.Global().Set("__gxGoldenReady", true)
		return
	}

	render := js.FuncOf(func(this js.Value, args []js.Value) any {
		if len(args) < 1 {
			return "golden: 缺 scene 参数"
		}
		var n goldenNode
		if err := json.Unmarshal([]byte(args[0].String()), &n); err != nil {
			return "golden: 解析 scene 失败: " + err.Error()
		}
		idGen = 0
		sceneRoot := buildNode(n)
		// 画布背景对齐：三端渲染器对"场景根 bg / 视口外区域"语义不同（Rust 默认
		// 深底 #0b1020 且只画根尺寸范围，浏览器 body 全白底）。为消除这类假差异，
		// 用一个"视口尺寸 + 白底"的 wrapper 包住原场景：原场景 width/height 语义
		// 完全不变，两端画布都变成同一块视口白底。Rust/Skia 对比侧须用同样 wrapper。
		vp := js.Global().Get("__gxGoldenViewport")
		vw, vh := 300, 200
		if vp.Type() == js.TypeObject && vp.Length() >= 2 {
			vw, vh = vp.Index(0).Int(), vp.Index(1).Int()
		}
		root := &scene.Node{
			Type: scene.NodeDiv, Kind: "div", ID: 0, // wrapper 占 0；buildNode 子树从 1 起
			Props:    map[string]any{"width": fmt.Sprintf("%d", vw), "height": fmt.Sprintf("%d", vh), "bg": "#ffffff"},
			Children: []*scene.Node{sceneRoot},
		}
		if err := w.Draw(root); err != nil {
			return "golden: Draw 失败: " + err.Error()
		}
		return "" // 空串表示成功
	})
	js.Global().Set("renderGolden", render)

	js.Global().Set("__gxGoldenReady", true)
	<-make(chan struct{})
}
