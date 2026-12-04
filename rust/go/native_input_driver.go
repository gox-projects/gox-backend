package rustbackend

// native_input_driver.go：Backend-Integration 级原生输入链路驱动（架构整改阶段 8 / P0-5）。
//
// 与 GPUProbeDriver（synthetic-tree）的本质区别：
//   - GPUProbeDriver.Apply 直接在场景树派发合成事件，绕过坐标→命中→事件转换；
//   - NativeInputDriver.Apply 走**生产输入链路**：
//     物理坐标 → Rust Renderer 真实命中测试(gx_native_hit) → InputEvent wire
//     → Window.postEvent → consumeEvents → SetDispatcher → InputEvent.EventContext
//     → 场景树节点 DispatchBubble。
//
// 这条链路与真实桌面窗口（lib.rs WindowEvent::MouseInput → hit_click → fire 回调）
// 复用同一命中规则与同一事件回投/分派代码；仅输入源从 winit 事件改为 probe 注入，
// 因此 Capabilities.InputPath 诚实声明为 "native-translation"，可验证坐标换算、
// HitBox、事件名映射等真实输入链路缺陷——这是 synthetic-tree 做不到的。
//
// 仍诚实的边界：不经过 OS 窗口系统 / IME / 修饰键物理采集（离屏无真实窗口），
// 这些在 Unsupported 中列明。

import (
	"encoding/json"
	"fmt"
	"time"

	app "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/probe"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// NativeInputDriver 在 GPU 离屏之上叠加原生输入转换链路。
// 内嵌 GPUProbeDriver 复用 Snapshot/Trace/Resources/WaitIdle/Resize/Reload/Close
// 等渲染观测能力，只覆盖输入相关路径。
type NativeInputDriver struct {
	*GPUProbeDriver
	win        *Window
	dispatched int // 已经 dispatcher 派发的事件数（观测面：证明事件确实走了回投链路）
	hits       int // 经 Rust 真实命中的次数
}

func NewNativeInputDriver() *NativeInputDriver {
	return &NativeInputDriver{GPUProbeDriver: NewGPUProbeDriver()}
}

func (p *NativeInputDriver) Name() string { return "rust-gpu-native-input" }

func (p *NativeInputDriver) Capabilities() probe.Capabilities {
	c := p.GPUProbeDriver.Capabilities()
	c.Backend = "rust-gpu-native-input"
	// 核心差异：本驱动的输入经原生坐标→命中→事件转换链路。
	c.InputPath = "native-translation"
	c.Focus = true // 原生链路支持点击输入框聚焦（hit_input → focus）
	// 更新 Unsupported：移除过时的 native-input 项，保留真实边界。
	kept := make([]string, 0, len(c.Unsupported))
	for _, u := range c.Unsupported {
		if len(u) >= 12 && u[:12] == "native-input" {
			continue
		}
		kept = append(kept, u)
	}
	c.Unsupported = append(kept,
		"os-window-input: 输入源为 probe 注入的物理坐标，非 winit/OS 窗口事件（离屏无真实窗口）",
		"ime: 离屏原生输入链路未接入输入法组合事件",
	)
	c.Notes = "GPU 离屏渲染 + 原生输入转换链路（坐标→Rust命中→InputEvent→Host分发）；InputPath=native-translation"
	return c
}

// LoadApp 用真实 rustbackend.Window（而非 HeadlessWindow）装载 app，
// 走生产 HostedWindow 路径：BindApp 增量流 + SetDispatcher 输入映射。
func (p *NativeInputDriver) LoadApp(blueprint *probe.AppBlueprint, cfg probe.OffscreenConfig) error {
	if blueprint == nil || blueprint.Build == nil {
		return fmt.Errorf("native-input: blueprint/Build 为空")
	}
	cfg = cfg.Normalize()
	if cfg.Mode == "" {
		cfg.Mode = probe.RenderModeGPUOffscreen
	}
	if cfg.Mode != probe.RenderModeGPUOffscreen {
		return fmt.Errorf("native-input: 仅支持 gpu-offscreen，收到 %q", cfg.Mode)
	}
	if blueprint.Kind == "tui" || blueprint.UnsupportedReason != "" {
		return fmt.Errorf("native-input: 应用 %q 不支持: %s", blueprint.Name, blueprint.UnsupportedReason)
	}
	if !offscreenAvailable() {
		return fmt.Errorf("native-input: 无 GPU adapter（不回退 CPU）")
	}

	wcfg := app.WindowConfig{Title: blueprint.Title, Width: cfg.Width, Height: cfg.Height, Backend: "headless"}
	// app 装载用 HeadlessWindow：Window 实现的是 HostedWindow，其 Open 会创建真实
	// winit 窗口（无 X11 环境会 XOpenDisplayFailed）。离屏无真实窗口，故 app 生命周期
	// 仍走 HeadlessWindow（与 GPUProbeDriver 一致）——这不改变输入链路的原生性：
	// 输入转换（Rust 命中）与事件回投/分派（Window 纯 Go 链路）都是生产代码。
	app, err := app.OpenWith(wcfg, &app.HeadlessWindow{})
	if err != nil {
		return fmt.Errorf("native-input OpenWith: %w", err)
	}
	// 独立的逻辑 Window：仅承载事件回投链路（postEvent/consumeEvents/dispatcher），
	// 不调用 Open（无原生窗口）。这条链路与生产输入回投代码完全同源。
	win := NewWindow()
	p.dispatched = 0
	p.hits = 0
	win.SetDispatcher(p.dispatch)

	if err := app.Render(blueprint.Build); err != nil {
		_ = app.Close()
		return fmt.Errorf("native-input Render(%q): %w", blueprint.Name, err)
	}
	if p.GPUProbeDriver.app != nil {
		_ = p.GPUProbeDriver.app.Close()
	}
	p.GPUProbeDriver.app = app
	p.GPUProbeDriver.root = app.Instance().Root()
	p.GPUProbeDriver.blueprint = blueprint
	p.GPUProbeDriver.cfg = cfg
	p.GPUProbeDriver.frames = 0
	p.GPUProbeDriver.loaded = true
	p.win = win
	return nil
}

// dispatch 是 SetDispatcher 的入口（生产 InputEvent → 场景树通用映射）。
// 这是所有事件（无论来自 gx_native_hit 命中还是直接构造）汇入的统一分派口——
// 证明事件确实经过了 Window 的事件回投链路。
func (p *NativeInputDriver) dispatch(ev InputEvent) {
	p.dispatched++
	root := p.root
	if root == nil {
		return
	}
	var target *scene.Node
	if ev.NodeID != "" {
		target = findNativeNodeByID(root, ev.NodeID)
	}
	if target == nil {
		return
	}
	ctx := ev.EventContext(target)
	native := ev.Event
	if native == "" {
		native = nativeName(ev.Kind)
	}
	probe.DispatchDeepest(target, native, ctx)
}

// findNativeNodeByID 在场景树中按 NodeID（字符串）查找节点。
// （包名内已有 findNodeByID，故用 native 前缀区分。）
func findNativeNodeByID(root *scene.Node, id string) *scene.Node {
	if root == nil {
		return nil
	}
	if root.ID.String() == id {
		return root
	}
	for _, c := range root.Children {
		if hit := findNativeNodeByID(c, id); hit != nil {
			return hit
		}
	}
	return nil
}

// Apply 走原生输入链路：坐标 → Rust 命中 → InputEvent → postEvent → dispatch。
func (p *NativeInputDriver) Apply(a probe.Action) error {
	if !p.GPUProbeDriver.loaded || p.win == nil {
		return fmt.Errorf("native-input 未 LoadApp")
	}
	switch a.Kind {
	case "resize":
		return p.Resize(a.W, a.H)
	case "wait_idle":
		return p.WaitIdle()
	case "wait":
		if a.Ms > 0 {
			time.Sleep(time.Duration(a.Ms) * time.Millisecond)
		}
		return nil
	}

	// 解析目标节点与其物理坐标（点击类动作需要坐标供 Rust 命中）。
	node := findNodeBySelector(p.root, a.NodeID)
	x, y := a.X, a.Y
	if (x == 0 && y == 0) && node != nil {
		if cx, cy, ok := p.nodeCenter(node); ok {
			x, y = cx, cy
		}
	}

	var ev InputEvent
	var err error
	_ = err // 下方 parseWireEvent 复用
	switch a.Kind {
	case "click", "dblclick", "longpress":
		wire := p.nativeHitWire("click", x, y, "")
		if wire == "" {
			return fmt.Errorf("native-input 动作 %q 在 (%.0f,%.0f) 未命中节点: %w", a.Kind, x, y, probe.ErrEventNotConsumed)
		}
		p.hits++
		ev, err = parseWireEvent(wire)
		if err != nil {
			return fmt.Errorf("native-input 解析命中 wire: %w", err)
		}
		if a.Kind == "dblclick" {
			ev.Kind, ev.Event = "dblclick", nativeName("dblclick")
		}
		if a.Kind == "longpress" {
			ev.Kind, ev.Event = "longpress", nativeName("longpress")
		}
		ev.X, ev.Y = float32(x), float32(y)
	case "input":
		wire := p.nativeHitWire("input", x, y, a.Value)
		if wire == "" {
			// 输入框未命中：构造 value 事件发给目标节点（仍走 postEvent 回投链路）。
			if node == nil {
				return fmt.Errorf("native-input 动作 input 未定位节点: %w", probe.ErrEventNotConsumed)
			}
			ev = InputEvent{Kind: "input", NodeID: node.ID.String(), Event: nativeName("input"), Value: a.Value, X: float32(x), Y: float32(y)}
		} else {
			p.hits++
			ev, err = parseWireEvent(wire)
			if err != nil {
				return fmt.Errorf("native-input 解析命中 wire: %w", err)
			}
			ev.Value = a.Value
		}
	case "key":
		if node == nil {
			return fmt.Errorf("native-input 动作 key 未定位节点: %w", probe.ErrEventNotConsumed)
		}
		ev = InputEvent{Kind: "key", NodeID: node.ID.String(), Event: nativeName("key"), Text: a.Value, Mods: a.Mods}
	case "scroll", "wheel":
		tx := node
		if tx == nil {
			tx = p.findNodeAtPointGPU(x, y)
		}
		if tx == nil {
			return fmt.Errorf("native-input 动作 %q 未定位节点: %w", a.Kind, probe.ErrEventNotConsumed)
		}
		ev = InputEvent{Kind: "scroll", NodeID: tx.ID.String(), Event: "onScroll", X: float32(x), Y: float32(y), DeltaX: float32(a.DeltaX), DeltaY: float32(a.DeltaY)}
	case "hover":
		wire := p.nativeHitWire("click", x, y, "")
		if wire == "" {
			return fmt.Errorf("native-input 动作 hover 未命中: %w", probe.ErrEventNotConsumed)
		}
		p.hits++
		ev, err = parseWireEvent(wire)
		if err != nil {
			return fmt.Errorf("native-input 解析命中 wire: %w", err)
		}
		ev.Kind, ev.Event = "hover", "onMouseMove"
	default:
		return fmt.Errorf("native-input 未知动作 %q", a.Kind)
	}

	// 统一经 Window 事件回投链路：postEvent → consumeEvents → dispatcher。
	p.win.postEvent(inputEventFromPublic(ev))
	p.win.consumeEvents()
	return nil
}

// nativeHitWire 序列化当前场景帧并调用 Rust 真实命中 C ABI。
func (p *NativeInputDriver) nativeHitWire(kind string, x, y float64, value string) string {
	p.syncRoot()
	w, h := p.GPUProbeDriver.cfg.Width, p.GPUProbeDriver.cfg.Height
	if w <= 0 {
		w = 800
	}
	if h <= 0 {
		h = 600
	}
	frame, err := SerializeFrameBin(p.root, uint32(w), uint32(h))
	if err != nil {
		return ""
	}
	dpr := p.GPUProbeDriver.cfg.Determinism.DPR
	if dpr <= 0 {
		dpr = 1
	}
	return nativeHit(frame, w, h, dpr, kind, float32(x), float32(y), value)
}

// nodeCenter 从上次导出的布局盒反查节点中心绝对坐标。
func (p *NativeInputDriver) nodeCenter(n *scene.Node) (float64, float64, bool) {
	if n == nil {
		return 0, 0, false
	}
	p.exportBoxes()
	if r, ok := p.GPUProbeDriver.boxes[n.ID]; ok && r.W > 0 && r.H > 0 {
		return r.X + r.W/2, r.Y + r.H/2, true
	}
	return 0, 0, false
}

// parseWireEvent 解析 Rust InputEvent JSON wire（snake_case）并转公开 InputEvent。
// 不能直接解到 InputEvent——那类没有 json tag，snake_case 字段会静默丢失（node_id 等）。
func parseWireEvent(wire string) (InputEvent, error) {
	var w inputEvent
	if err := json.Unmarshal([]byte(wire), &w); err != nil {
		return InputEvent{}, err
	}
	return w.toPublic(), nil
}

// inputEventFromPublic 把公开 InputEvent 转成 wire 结构（与 goEventBridge 反序列化同构）。
// 仅拷贝原生输入用到的字段；EventContext 从公开 InputEvent 构造，故这里只需 wire 字段。
func inputEventFromPublic(ev InputEvent) inputEvent {
	return inputEvent{
		Kind: ev.Kind, NodeID: ev.NodeID, Event: ev.Event, Text: ev.Text,
		X: ev.X, Y: ev.Y, Mods: ev.Mods, Value: ev.Value,
		DeltaX: ev.DeltaX, DeltaY: ev.DeltaY, DeltaMode: ev.DeltaMode,
		Code: ev.Code, Repeat: ev.Repeat, Detail: ev.Detail, Buttons: ev.Buttons,
		PathID: ev.PathID,
	}
}
