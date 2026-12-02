package rustbackend

// probe_driver.go：Rust/wgpu 后端对 AI 探针协议（gox-core/runtime/probe）的实现。
//
// 能力现实（诚实声明，见 Capabilities）：
//   - Rust 是真实桌面后端，wgpu 需要原生窗口句柄，**无 headless**；
//   - 生产路径无像素 readback（gx_gpu_read_rgba 在 GPU 构建恒返回 2）；
//   - 无 Go→Rust 事件注入 C ABI。
//
// 因此本 adapter 的定位是"协议一致性 + 结构观测"：
//   - Load 用真实序列化路径（SerializeFrameBin）→ mirrorApply 让 Rust 后端
//     实际接收场景树，并用 mirrorNodeCount 校验节点数一致；
//   - Snapshot 的 tree 用共享 probe.BuildTree（gxscene 树），布局尺寸取
//     gxscene.MeasuredSize（Taffy 实测回流），screenshot=false；
//   - Apply 在 Go 侧对场景树直接派发（验证 handler 逻辑与三端一致），
//     不伪装成真实窗口输入。
//
// 这让三端用同一套命令跑通 P0 观察 + P1 断言闭环，同时不掩盖 Rust 的能力边界。

import (
	"fmt"
	"strings"
	"time"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

// ProbeDriver 实现 probe.Driver（Rust 后端结构观测模式）。
type ProbeDriver struct {
	root     *gxscene.Node
	width    int
	height   int
	mirrorOK bool
	nodeCount int
	loaded   bool
}

func NewProbeDriver() *ProbeDriver { return &ProbeDriver{} }

func (p *ProbeDriver) Name() string { return "rust" }

func (p *ProbeDriver) Capabilities() probe.Capabilities {
	return probe.Capabilities{
		Backend: "rust", Screenshot: false, Tree: true, Layout: true,
		Click: true, Input: true, Scroll: true, Key: true, Focus: false,
		Notes: "结构观测：Rust 真实接收 frame(mirror)；截图需原生窗口+readback(当前GPU未实现)；事件在Go侧按场景树派发验证一致性",
	}
}

func (p *ProbeDriver) Load(root *gxscene.Node, width, height int) error {
	if width <= 0 {
		width = 800
	}
	if height <= 0 {
		height = 600
	}
	// 真实序列化 → Rust mirror 接收（验证场景树能被后端协议正确解析）。
	frame, err := SerializeFrameBin(root, uint32(width), uint32(height))
	if err != nil {
		return fmt.Errorf("Rust probe 序列化失败: %w", err)
	}
	mirrorReset()
	applied := mirrorApply(frame)
	p.mirrorOK = applied >= 0
	p.nodeCount = mirrorNodeCount()
	if !p.mirrorOK {
		return fmt.Errorf("Rust probe mirrorApply 失败: %d", applied)
	}
	p.root, p.width, p.height, p.loaded = root, width, height, true
	return nil
}

func (p *ProbeDriver) Close() error {
	p.loaded = false
	return nil
}

// boxProvider 从 gxscene.MeasuredSize 取后端实测尺寸（Taffy 回流）。
// X/Y 无回流（Rust debug_boxes 需真实窗口），置 0，AI 观察时以 W/H 为准。
func boxProvider(id gxscene.NodeID) (probe.Rect, probe.Rect, bool, bool) {
	if m, ok := gxscene.MeasuredSize(id); ok {
		return probe.Rect{W: m.W, H: m.H}, probe.Rect{}, false, true
	}
	return probe.Rect{}, probe.Rect{}, false, false
}

func (p *ProbeDriver) Snapshot(opts probe.SnapshotOpts) (*probe.Snapshot, error) {
	if !p.loaded {
		return nil, fmt.Errorf("Rust probe 未 Load")
	}
	snap := &probe.Snapshot{Backend: "rust", Viewport: probe.Rect{W: float64(p.width), H: float64(p.height)}}
	if opts.WithTree {
		snap.Tree = probe.BuildTree(p.root, boxProvider, opts.PropsLimit)
	}
	if opts.Screenshot {
		return snap, fmt.Errorf("Rust/wgpu 后端当前无生产像素 readback（Screenshot=false）；请用 Skia 后端做像素级 Golden")
	}
	return snap, nil
}

func (p *ProbeDriver) Apply(a probe.Action) error {
	if !p.loaded {
		return fmt.Errorf("Rust probe 未 Load")
	}
	// wait：显式等待毫秒，用于动画/异步稳定；不伪装成事件。
	if a.Kind == "wait" {
		if a.Ms > 0 {
			time.Sleep(time.Duration(a.Ms) * time.Millisecond)
		}
		return nil
	}
	node := findNodeBySelector(p.root, a.NodeID)
	if node == nil && (a.X != 0 || a.Y != 0) {
		node = findNodeAtPoint(p.root, a.X, a.Y)
	}
	if node == nil {
		return fmt.Errorf("Rust probe 动作 %q 未定位节点", a.Kind)
	}
	native := nativeName(a.Kind)
	se := gxscene.NewSyntheticEvent(native, node, nil)
	se.X, se.Y = a.X, a.Y
	se.SetData(gxscene.EventFieldValue, a.Value)
	if a.Kind == "scroll" {
		se.SetData(gxscene.EventFieldScrollTop, a.Top)
		se.SetData(gxscene.EventFieldScrollLeft, a.Left)
	}
	if a.Kind == "wheel" || a.Kind == "drag" {
		dx, dy := a.DeltaX, a.DeltaY
		if a.Kind == "drag" {
			dx, dy = a.ToX-a.X, a.ToY-a.Y
		}
		se.SetData(gxscene.EventFieldDeltaX, dx)
		se.SetData(gxscene.EventFieldDeltaY, dy)
	}
	if !probe.DispatchDeepest(node, native, gxscene.EventContext{Synthetic: se}) {
		return fmt.Errorf("Rust probe 事件 %q 未命中 handler", native)
	}
	return nil
}

// NodeCount 返回 Rust mirror 实际接收的节点数（验证三端协议一致性用）。
func (p *ProbeDriver) NodeCount() int { return p.nodeCount }

func findNodeBySelector(root *gxscene.Node, selector string) *gxscene.Node {
	// 阶段 3：统一委托给 core 的选择器实现，支持 gx-name/id/text/class=/
	// data-action=/data-index= 等属性选择器，保证三端语义一致。
	return probe.FindSceneNode(root, selector)
}

// findNodeAtPoint 用 gxscene.MeasuredSize 的 W/H 做简易命中（从左上原点累加）。
func findNodeAtPoint(root *gxscene.Node, x, y float64) *gxscene.Node {
	var found *gxscene.Node
	var walk func(*gxscene.Node, float64, float64)
	walk = func(n *gxscene.Node, ox, oy float64) {
		if found != nil || n == nil {
			return
		}
		m, ok := gxscene.MeasuredSize(n.ID)
		if ok && m.W > 0 && m.H > 0 {
			if x >= ox && x <= ox+m.W && y >= oy && y <= oy+m.H && len(n.Children) == 0 {
				found = n
				return
			}
			for _, c := range n.Children {
				walk(c, ox, oy)
			}
		} else {
			for _, c := range n.Children {
				walk(c, ox, oy)
			}
		}
	}
	walk(root, 0, 0)
	return found
}

func nativeName(kind string) string {
	switch kind {
	case "hover", "mousemove":
		return "onMouseMove"
	case "key", "keydown":
		return "onKeyDown"
	case "keyup":
		return "onKeyUp"
	case "longpress":
		return "onLongPress"
	case "drag":
		return "onDrag"
	case "dblclick":
		return "onDblClick"
	default:
		if len(kind) > 0 && kind[0] >= 'a' && kind[0] <= 'z' {
			return "on" + strings.ToUpper(kind[:1]) + kind[1:]
		}
		return kind
	}
}
