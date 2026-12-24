// PULSE Dashboard —— 用 GX 预制组件库 + Rust 后端渲染的端到端验证。
// 验证：预制控件跨后端复用（同一套 widgets 同款跑在 Skia 与 Rust 后端）、
// 首帧全量快照 + signal 更新走增量动作（SetText/SetAttr）+ IME 输入回传。
package main

import (
	Signal "github.com/robertpanvip/gox-core/runtime/signal"
	"fmt"
	"time"

	rb "github.com/gox-projects/gox-backend/rust/go"
	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/canvas"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/signal"
	widgets "github.com/robertpanvip/gox-core/widgets"
)

// textNode 用 Template 造一个带样式的文本组件（host 没有独立 Text 构造函数）。
// value 可以是静态字符串或 func() any 的动态 getter。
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
		// value 可能是动态 getter（signal 派生的 func() any），需调用取值。
		if g, ok := value.(func() any); ok {
			return g()
		}
		return value
	})
}

func main() {
	fmt.Println("[demo] Rust backend version:", rb.Version())

	var count = signal.New(42)
	var name = signal.New("operator")
	var load = signal.New(68)

	// 每 1.2 秒自增，触发增量动作（SetText + SetAttr）
	go func() {
		for {
			time.Sleep(1200 * time.Millisecond)
			count(count() + 1)
			load((load() + 7) % 101)
		}
	}()

	// 接入层装配：gx.use(Backend) → Use(接口值) + 逐窗 Render。核心 gxapp
	// 不 import 本后端，依赖方向保持单向（后端实现 gxapp.Backend 接口形状）。
	handle := gxapp.Use(rb.NewBackend())
	// 注册 Rust 后端的文件对话框能力：FilePicker 组件点击时由它弹出原生对话框。
	rb.RegisterFileDialog()
	app, err := handle.Render(func() any { return scene.Render(scene.Template{}) },
		gxapp.WindowConfig{Title: "PULSE Dashboard", Width: 760, Height: 560})
	if err != nil {
		panic(err)
	}
	defer handle.Close()

	// 全部外观来自预制组件库；业务只描述语义。Rust 后端理解同一套属性
	// （含 align-items/justify-content 与样式继承），无需改一行组件代码。
	app.Render(func() any {
		return widgets.Col(widgets.FlexProps{Width:Signal.New("760"),Gap:Signal.New("14"),Padding:"20",Align:Signal.New("center"),Children:func() any {
				return []any{
					// 标题
					textNode("PULSE · 脉冲看板", "#e2e8f0", "26"),
					// 三张卡片（预制 Card）
					widgets.Row(widgets.FlexProps{Gap:Signal.New("14"),Children:func() any {
							return []any{
								widgets.Card(widgets.CardProps{
									Title: signal.New("请求量"), Tone: signal.New("cyan"), Width: signal.New("208"),
									Children: textNode(func() any { return fmt.Sprint(count()) }, "#2dd4bf", "28"),
								}),
								widgets.Card(widgets.CardProps{
									Title: signal.New("吞吐量"), Tone: signal.New("purple"), Width: signal.New("208"),
									Children: textNode(func() any { return fmt.Sprint(count() * 2) }, "#a78bfa", "28"),
								}),
								widgets.Card(widgets.CardProps{
									Title: signal.New("运行时长"), Tone: signal.New("orange"), Width: signal.New("208"),
									Children: textNode("99.98%", "#fb923c", "28"),
								}),
							}
						},Align:Signal.New(""),AlignItems:Signal.New(""),Justify:Signal.New(""),Width:Signal.New(""),}),
					// 进度条（预制 Progress，signal 驱动）
					widgets.Progress(widgets.ProgressProps{
						Value: signal.Computed(func() int { return load() }), Tone: signal.New("cyan"),
						Width: signal.New("360"), Label: signal.New("系统负载"),
					}),
					// 徽章行（预制 Badge）
					widgets.Row(widgets.FlexProps{Gap:Signal.New("10"),Children:func() any {
							return []any{
								widgets.Badge(widgets.BadgeProps{Label: signal.New("LIVE"), Tone: signal.New("green"), Dot: signal.New(true)}),
								widgets.Badge(widgets.BadgeProps{Label: signal.New("RUST BACKEND"), Tone: signal.New("cyan")}),
								widgets.Badge(widgets.BadgeProps{Label: signal.New("GRX2 增量"), Tone: signal.New("purple")}),
							}
						},Align:Signal.New(""),AlignItems:Signal.New(""),Justify:Signal.New(""),Width:Signal.New(""),}),
					// 分隔线（预制 Divider）
					widgets.Divider(widgets.DividerProps{Width: signal.New("360")}),
					// canvas 原语：用预制 Canvas 组件画一张折线图（Rust 端 tiny-skia / Skia 端原生绘制）
					widgets.Canvas(widgets.CanvasProps{Width:"360",Height:"70",Bg:"#0b1020",BorderRadius:"8",Ops:func() []canvas.Op {
							return []canvas.Op{
								{Kind: canvas.OpLine, X1: 0, Y1: 60, X2: 360, Y2: 60, Stroke: "#334155", StrokeWidth: 1},
								{Kind: canvas.OpLine, X1: 0, Y1: 30, X2: 360, Y2: 30, Stroke: "#334155", StrokeWidth: 1},
								{Kind: canvas.OpPath, D: "M0 55 L60 40 L120 48 L180 20 L240 35 L300 12 L360 25", Stroke: "#2dd4bf", StrokeWidth: 2},
								{Kind: canvas.OpCircle, CX: 300, CY: 12, R: 4, Fill: "#fb923c"},
							}
						},}),
					// 交互组件验证（预制 Slider / Switch / Segmented）
					widgets.Slider(widgets.SliderProps{Value:Signal.Computed(func() float64 { return float64(load()) }),Min:0,Max:100,Width:"360",OnChange:widgets.BindNumber(func(v float64) { load(int(v)) }),Tone:Signal.New(""),Label:Signal.New(""),}),
					widgets.Switch(widgets.SwitchProps{Label:Signal.New("启用实时刷新"),Checked:Signal.New(true),Tone:Signal.New(""),}),
					widgets.Segmented(widgets.SegmentedProps{Options:[]string{"CPU", "MEM", "NET"},Value:Signal.New("CPU"),Tone:Signal.New(""),Width:Signal.New(""),}),
					// 输入框（预制 Input，稳定 id + 受控 value）
					widgets.Input(widgets.InputProps{
						Id: signal.New("demo-input"), Value: name,
						Width: signal.New("360"), Placeholder: signal.New("点击后输入…"),
						OnInput: widgets.BindInput(func(s string) { name(s) }),
					}),
					// 新增组件验证：Tooltip / TimePicker / FilePicker / Table 均走同一套 GX 场景树。
					widgets.Tooltip(widgets.TooltipProps{Trigger:func() any {
							return widgets.Button(widgets.ButtonProps{Label: signal.New("悬停我"), Variant: signal.New("secondary")})
						},Content:func() any { return textNode("这是 Tooltip 提示", "#ffffff", "12") },Placement:Signal.New("top"),Open:Signal.New(false),Offset:Signal.New(""),Width:Signal.New(""),}),
					widgets.TimePicker(widgets.TimePickerProps{Value:func() any { return "09:30" },OnChange:widgets.BindValue(func(string) {}),Width:Signal.New(""),Tone:Signal.New(""),Placeholder:Signal.New(""),}),
					widgets.FilePicker(widgets.FilePickerProps{Label:Signal.New("选择文件…"),OnPick:widgets.BindPick(func([]string) {}),Width:Signal.New(""),Tone:Signal.New(""),}),
					widgets.Table(widgets.TableProps{Columns:[]widgets.TableColumn{
							{Key: "k", Title: "键", Width: "120", Sortable: true},
							{Key: "v", Title: "值", Width: "120"},
						},Rows:func() any { return []any{[]string{"A", "1"}, []string{"B", "2"}} },RowHeight:32,ViewportHeight:72,Width:Signal.New(""),}),
					// 底部说明
					textNode("IME: 点击输入框后，中文组合串/上屏字经回调写回 signal", "#2dd4bf", "13"),
				}
			},AlignItems:Signal.New(""),Justify:Signal.New(""),})
	})

	// rustbackend 专属扩展（BindApp 增量流 / SetDispatcher 输入映射）按能力
	// 经 WindowOf 取回窗口实例后调用——接入层接口保持后端无关。
	win := handle.WindowOf(app).(*rb.Window)

	win.BindApp(app)

	// 连击 tracker：400ms 同点位累计 pointer_down，供 Input 双击选词/三击选行。
	inputHit := rb.NewHitTranslator()

	win.SetDispatcher(func(ev rb.InputEvent) {
		// 真实鼠标移入/移出 → onMouseEnter/onMouseLeave（Tooltip 等 hover 组件依赖）。
		rb.DispatchHoverEvent(app.Instance().Root(), ev)
		// 统一文本输入命令（阶段 5/6）：Rust 只发语义命令，编辑行为由 GoX widgets 决定。
		if applyTextCommand(app, func() string { return name() }, ev) {
			return
		}
		// Input 指针命中：字级命中（hit_node_id 反查实例 + char_index 精准定位）+ 连击选词/选行。
		// 命中落到哪个输入框由渲染层回传的节点 id 决定，避免多输入框跨框错配。
		if hit, ok := inputHit.ToInputHit(ev); ok {
			if widgets.ApplyInputHit(app.Instance().Root(), hit) {
				return
			}
		}
		switch ev.Kind {
		case "focus":
			// 命中输入框 → 设焦点（预制 Input 的边框/光标由 signal 自动重绘）
			widgets.Focus(findNode(app, ev.NodeID))
			fmt.Printf("[demo] focus node=%s\n", ev.NodeID)
		case "click":
			fmt.Printf("[demo] click node=%s event=%s\n", ev.NodeID, ev.Event)
		}
	})

	if err := handle.Run(); err != nil { // Host 唯一主循环（P4 目标态）：app.Run 已退化为 no-op
		panic(err)
	}
}

// findNode 在应用当前帧场景树里按 nodeID 找节点。
func findNode(app *gxapp.App, id string) *scene.Node {
	return findNodeIn(app.Instance().Root(), id)
}

func findNodeIn(n *scene.Node, id string) *scene.Node {
	if n == nil {
		return nil
	}
	if n.ID.String() == id {
		return n
	}
	for _, c := range n.Children {
		if hit := findNodeIn(c, id); hit != nil {
			return hit
		}
	}
	return nil
}

// focusedInput 从当前帧取回聚焦的输入框节点（按稳定 id 定位）。
func focusedInput(app *gxapp.App) *scene.Node {
	return widgets.FocusedInputIn(app.Instance().Root())
}

// applyTextCommand 把 Rust 事件翻译成中立命令，交给 gox-core 通用适配器执行。
// 装配层只剩三件事：事件→命令转换、构造 target、注入平台能力（剪贴板/Escape）。
// 编辑语义只此一份（widgets.ApplyTextCommand），单行 Input 与多行 Editor 共用。
func applyTextCommand(app *gxapp.App, value func() string, ev rb.InputEvent) bool {
	cmd, ok := rb.ToTextCommand(ev)
	if !ok {
		return false
	}
	target := &widgets.InputTarget{Node: focusedInput(app), Value: value}
	env := widgets.TextCommandEnv{
		ClipboardGet: rb.ClipboardGet,
		ClipboardSet: func(s string) { rb.ClipboardSet(s) },
		Escape:       func() { fmt.Println("[demo] escape: cancelled composition/selection") },
	}
	consumed := widgets.ApplyTextCommand(target, cmd, env)
	if consumed {
		fmt.Printf("[demo] %s -> name=%q\n", ev.Kind, value())
	}
	return consumed
}
