// SVG 元素精确点击 Demo —— 展示 resvg 栅格化 + ID 颜色缓冲的像素级命中。
//
// 运行：go run ./cmd/svgpick  （打开窗口，点击图中的不规则色块）
//
// 交互：点击红色块 / 蓝色块（含重叠区）/ 黄色环线 / "SVG" 文字，界面下方
// 回显被点中的图元 id；点击环心空洞、字间隙或空白处不命中（穿透）。
//
// 机制：视觉层由 resvg 栅格化（渐变/透明度/描边全保留），命中层用离屏
// ID 颜色缓冲逐图元读像素反查 id，经 e.Synthetic.Data["pathId"] 回传业务。
// 文字开启 text 字体栈后 flatten 成真实 glyph path，按精确字形轮廓命中。
// 离线端到端验证见 svg_pick_e2e_test.go（走 gx_native_hit C ABI）。
package main

import (
	Signal "github.com/robertpanvip/gox-core/runtime/signal"
	"encoding/base64"
	"fmt"

	rb "github.com/gox-projects/gox-backend/rust/go"
	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/probe"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/signal"
	widgets "github.com/robertpanvip/gox-core/widgets"
)

// 三个不规则图元 + 一段文字 + 背景矩形。bg 不参与拾取。
// 注意：只有带 id 的 path/rect/text 可被点击；渐变(fill=url)/透明度只影响视觉，
// 不污染 ID 图。文字按字形轮廓命中，笔画之间的空隙会穿透。
const svgSource = `<svg xmlns="http://www.w3.org/2000/svg" width="480" height="320" viewBox="0 0 480 320">
  <defs>
    <linearGradient id="grad" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="#ff8a5b"/><stop offset="1" stop-color="#e8543f"/>
    </linearGradient>
  </defs>
  <rect id="bg" x="0" y="0" width="480" height="320" fill="#12121c"/>
  <path id="blob-a" d="M 30 60 C 100 20, 190 40, 180 120 C 170 200, 100 220, 55 190 C 15 160, 15 110, 30 60 Z" fill="url(#grad)"/>
  <path id="blob-b" d="M 160 100 C 250 70, 340 110, 330 190 C 320 260, 240 270, 190 230 C 150 195, 140 130, 160 100 Z" fill="#3d8bfd" fill-opacity="0.85"/>
  <path id="ring-c" d="M 400 160 m -45 0 a 45 45 0 1 0 90 0 a 45 45 0 1 0 -90 0" fill="none" stroke="#ffd23f" stroke-width="14"/>
  <text id="word-svg" x="228" y="52" font-size="34" font-family="DejaVu Sans, sans-serif" font-weight="bold" fill="#5eead4">SVG</text>
</svg>`

func svgDataURI() string {
	return "data:image/svg+xml;base64," + base64.StdEncoding.EncodeToString([]byte(svgSource))
}

func textNode(value any, color, size string) *scene.Instance {
	return scene.Render(scene.Template{
		Ops: []scene.Op{
			{Code: scene.OpElem, Arg: "span"},
			{Code: scene.OpAttr, Key: "color", Arg: color},
			{Code: scene.OpAttr, Key: "font-size", Arg: size},
			{Code: scene.OpDynChild, Slot: 0},
			{Code: scene.OpClose},
		},
		N: 1,
	}, func() any {
		if g, ok := value.(func() any); ok {
			return g()
		}
		return value
	})
}

func main() {
	var picked = signal.New("（点击图元）")
	handle := gxapp.Use(rb.NewBackend())
	defer handle.Close()

	app, err := handle.Render(func() any { return scene.Render(scene.Template{}) },
		gxapp.WindowConfig{Title: "SVG 精确点击 Demo", Width: 520, Height: 460})
	if err != nil {
		panic(err)
	}

	// img 节点带 onClick handler：从 SyntheticEvent.Data 读出 pathId 并回显。
	// 视觉图与 ID 图共用同一 src，object-fit=fill 保证点击坐标与像素一一对应。
	app.Render(func() any {
		return widgets.Col(widgets.FlexProps{Width:Signal.New("520"),Gap:Signal.New("12"),Padding:"18",Align:Signal.New("center"),Bg:"#0b0b12",Children:func() any {
				return []any{
					textNode("点击色块 / 环线 / SVG 文字，下面回显被点中的 id", "#94a3b8", "14"),
					scene.Render(scene.Template{Ops: []scene.Op{
						{Code: scene.OpElem, Arg: "img"},
						{Code: scene.OpAttr, Key: "src", Arg: svgDataURI()},
						{Code: scene.OpAttr, Key: "width", Arg: "480"},
						{Code: scene.OpAttr, Key: "height", Arg: "320"},
						{Code: scene.OpAttr, Key: "object-fit", Arg: "fill"},
						{Code: scene.OpEvent, Key: "onClick", Slot: 0},
						{Code: scene.OpClose},
					}, N: 1}, func() any {
						return scene.Handler(func(e scene.EventContext) {
							if e.Synthetic == nil {
								return
							}
							if id, ok := e.Synthetic.Data["pathId"].(string); ok && id != "" {
								picked("命中: " + id)
							}
						})
					}),
					textNode(func() any { return picked() }, "#5eead4", "18"),
				}
			},AlignItems:Signal.New(""),Justify:Signal.New(""),})
	})

	win := handle.WindowOf(app).(*rb.Window)
	win.BindApp(app)
	win.SetDispatcher(func(ev rb.InputEvent) {
		// SetDispatcher 替换了默认派发链，需手动把 click 派发到场景节点 handler，
		// 否则 img 的 onClick 不会被调用（回显不更新）。
		if ev.Kind == "click" {
			// 注意：wire 的 ev.NodeID 是 GRX 渲染索引，不等于场景树 NodeID，
			// 不能据此 findNodeByID。这里按“带 onClick 的 img”定位 SVG 节点，
			// 再把 wire 事件（含 pathId）经 EventContext 派发给它的 handler。
			if target := findSvgImg(app.Instance().Root()); target != nil {
				probe.DispatchDeepest(target, "onClick", ev.EventContext(target))
			}
			if ev.PathID != "" {
				fmt.Printf("[svgpick] click path_id=%s\n", ev.PathID)
			}
		}
	})

	if err := handle.Run(); err != nil {
		panic(err)
	}
}

// findSvgImg 在当前帧场景树里找带 onClick 的 img 节点（即本 demo 的 SVG）。
func findSvgImg(n *scene.Node) *scene.Node {
	if n == nil {
		return nil
	}
	if n.Kind == "img" && n.Handlers["onClick"] != nil {
		return n
	}
	for _, c := range n.Children {
		if hit := findSvgImg(c); hit != nil {
			return hit
		}
	}
	return nil
}
