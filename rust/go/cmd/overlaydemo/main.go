// overlaydemo 验证 Popover 浮层在 Rust 后端的端到端渲染：默认打开一个下拉菜单，
// 便于无交互环境首帧截图验证浮层定位与层级。
package main

import (
	Signal "github.com/robertpanvip/gox-core/runtime/signal"
	"fmt"

	rb "github.com/gox-projects/gox-backend/rust/go"
	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/signal"
	widgets "github.com/robertpanvip/gox-core/widgets"
)

func textNode(value string, color, size string) *scene.Instance {
	return scene.Render(scene.Template{
		Ops: []scene.Op{
			{Code: scene.OpElem, Arg: "span"},
			{Code: scene.OpAttr, Key: "color", Arg: color},
			{Code: scene.OpAttr, Key: "font-size", Arg: size},
			{Code: scene.OpChildText, Arg: value},
			{Code: scene.OpClose},
		},
	})
}

func menuItem(label string) *scene.Instance {
	return scene.Render(scene.Template{
		Ops: []scene.Op{
			{Code: scene.OpElem, Arg: "div"},
			{Code: scene.OpAttr, Key: "padding", Arg: "8"},
			{Code: scene.OpAttr, Key: "font-size", Arg: "15"},
			{Code: scene.OpAttr, Key: "color", Arg: widgets.ThemeText},
			{Code: scene.OpChildText, Arg: label},
			{Code: scene.OpClose},
		},
	})
}

func main() {
	fmt.Println("[overlaydemo] Rust backend:", rb.Version())

	// 默认打开，方便首帧截图验证浮层。
	state := widgets.NewPopoverState(true)

	// 接入层装配：gx.use(Backend) → Use(接口值) + 逐窗 Render。
	handle := gxapp.Use(rb.NewBackend())
	app, err := handle.Render(func() any {
		return widgets.Col(widgets.FlexProps{Width:Signal.New("640"),Height:"480",Padding:"24",Gap:Signal.New("16"),Bg:widgets.ThemeBg,Align:Signal.New("center"),Children:func() any {
				return []any{
					textNode("Popover / Select 浮层验证", widgets.ThemeAccent, "20"),
					// 触发按钮 + 浮层
					widgets.Popover(widgets.PopoverProps{State:state,Placement:Signal.New("bottom-start"),Offset:Signal.New("8"),Width:Signal.New("180"),Trigger:func() any {
							return widgets.Button(widgets.ButtonProps{Label: signal.New("选择项 ▾"), Variant: signal.New("primary")})
						},Content:func() any {
							return widgets.Col(widgets.FlexProps{Gap:Signal.New("2"),Children:func() any {
									return []any{
										menuItem("选项一 · Alpha"),
										menuItem("选项二 · Beta"),
										menuItem("选项三 · Gamma"),
									}
								},Align:Signal.New(""),AlignItems:Signal.New(""),Justify:Signal.New(""),Width:Signal.New(""),})
						},Open:Signal.New(false),NoScrim:Signal.New(false),}),
					textNode("上方内容层，用于验证浮层盖在其之上", widgets.ThemeMuted, "13"),
				}
			},AlignItems:Signal.New(""),Justify:Signal.New(""),})
	}, gxapp.WindowConfig{Title: "Overlay Demo", Width: 640, Height: 480})
	if err != nil {
		panic(err)
	}
	defer handle.Close()

	// rustbackend 专属扩展经 WindowOf 取回窗口实例后调用——接入层接口保持后端无关。
	win := handle.WindowOf(app).(*rb.Window)

	win.BindApp(app)

	// 事件回传：命中节点后派发到场景树，触发 Popover scrim 的 onClick 关闭浮层。
	win.SetDispatcher(func(ev rb.InputEvent) {
		fmt.Printf("[overlaydemo] event kind=%s node=%s event=%s\n", ev.Kind, ev.NodeID, ev.Event)
		if ev.Kind != "click" {
			return
		}
		n := findNode(app.Instance().Root(), ev.NodeID)
		fmt.Printf("[overlaydemo] findNode -> %v\n", n != nil)
		if n == nil {
			var dump func(*scene.Node, int)
			dump = func(nd *scene.Node, d int) {
				if d > 6 {
					return
				}
				fmt.Printf("[overlaydemo]   tree id=%s kind=%s role=%v\n", nd.ID, nd.Kind, nd.Props["gx-role"])
				for _, c := range nd.Children {
					dump(c, d+1)
				}
			}
			dump(app.Instance().Root(), 0)
		}
		if n != nil {
			n.DispatchBubble("onClick", scene.EventContext{
				Synthetic: &scene.SyntheticEvent{
					Type: scene.EvClick, NativeName: "onClick",
					Target: n, CurrentTarget: n,
					X: float64(ev.X), Y: float64(ev.Y),
				},
			})
		}
	})

	if err := handle.Run(); err != nil { // Host 唯一主循环（P4 目标态）：app.Run 已退化为 no-op
		panic(err)
	}
}

func findNode(n *scene.Node, id string) *scene.Node {
	if n == nil {
		return nil
	}
	if n.ID.String() == id {
		return n
	}
	for _, c := range n.Children {
		if hit := findNode(c, id); hit != nil {
			return hit
		}
	}
	return nil
}
