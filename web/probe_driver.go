//go:build !js || !wasm

package gxweb

// probe_driver.go：Web 后端对 AI 探针协议（gox-core/runtime/probe）的实现。
//
// Web 后端 native 环境用 memDriver（内存 DOM 镜像）：能提供结构化节点树、
// 计算样式、命中矩形、事件回投，但**没有真实像素**——截图要在浏览器里由
// CDP/Playwright 完成。因此本 adapter 诚实声明 Screenshot=false，避免 AI
// 误以为拿到了可视觉评判的图。tree/layout/事件/断言在 native 下完整可用，
// 与 Skia/Rust 共用 probe 协议的断言/diff 引擎。

import (
	"fmt"
	"strconv"
	"strings"
	"time"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

// ProbeDriver 实现 probe.Driver（Web/native memDriver 模式）。
type ProbeDriver struct {
	w      *Window
	d      *memDriver
	root   *gxscene.Node
	width  int
	height int
	loaded bool
}

func NewProbeDriver() *ProbeDriver { return &ProbeDriver{} }

func (p *ProbeDriver) Name() string { return "web" }

func (p *ProbeDriver) Capabilities() probe.Capabilities {
	return probe.Capabilities{
		Backend: "web", Screenshot: false, Tree: true, Layout: true,
		Click: true, Input: true, Scroll: true, Key: true, Focus: true,
		Notes: "native memDriver：DOM 镜像树/样式/矩形/事件可用；像素截图需浏览器 CDP",
	}
}

func (p *ProbeDriver) Load(root *gxscene.Node, width, height int) error {
	if width <= 0 {
		width = 800
	}
	if height <= 0 {
		height = 600
	}
	d := newMemDriver()
	w := NewWithDriver(d)
	cfg := gxapp.DefaultConfig()
	cfg.Width, cfg.Height = width, height
	if err := w.Open(cfg); err != nil {
		return fmt.Errorf("web probe Open: %w", err)
	}
	if err := w.Draw(root); err != nil {
		return fmt.Errorf("web probe Draw: %w", err)
	}
	p.w, p.d, p.root = w, d, root
	p.width, p.height, p.loaded = width, height, true
	return nil
}

func (p *ProbeDriver) Close() error {
	p.loaded = false
	return nil
}

// boxProvider 从 memDriver 的 ElemID→场景 ID 映射构造布局盒查询。
func (p *ProbeDriver) boxProvider() probe.BoxProvider {
	return func(id gxscene.NodeID) (probe.Rect, probe.Rect, bool, bool) {
		m := p.w.nodes[id]
		if m == nil {
			return probe.Rect{}, probe.Rect{}, false, false
		}
		x, y, w, h, ok := p.d.Rect(m.elem)
		if !ok {
			return probe.Rect{}, probe.Rect{}, false, false
		}
		return probe.Rect{X: float64(x), Y: float64(y), W: float64(w), H: float64(h)}, probe.Rect{}, false, true
	}
}

func (p *ProbeDriver) Snapshot(opts probe.SnapshotOpts) (*probe.Snapshot, error) {
	if !p.loaded {
		return nil, fmt.Errorf("web probe 未 Load")
	}
	snap := &probe.Snapshot{
		Backend: "web",
		Viewport: probe.Rect{W: float64(p.width), H: float64(p.height)},
		Frames: int(p.w.Frames()),
	}
	if opts.WithTree {
		snap.Tree = probe.BuildTree(p.root, p.boxProvider(), opts.PropsLimit)
		// Web 端补充 CSS 计算样式面（GX props → CSS 的透传结果），作为 attrs 一部分。
		p.enrichComputedStyle(snap.Tree)
	}
	if opts.Screenshot {
		return snap, fmt.Errorf("web/native memDriver 不支持像素截图（Screenshot=false）；请用浏览器 CDP 截图")
	}
	return snap, nil
}

// enrichComputedStyle 把每个有名节点的计算样式合并进 Props（css-* 前缀），
// 让 AI 观察到"实际下传给浏览器的 CSS"，而不只是 GX 源属性。
func (p *ProbeDriver) enrichComputedStyle(tree []*probe.TreeNode) {
	for _, n := range probe.FlattenTree(tree) {
		if n.ID == "" {
			continue
		}
		id, err := strconv.ParseUint(n.ID, 10, 64)
		if err != nil {
			continue
		}
		cs := p.w.ComputedStyle(gxscene.NodeID(id), "")
		if len(cs) == 0 {
			continue
		}
		if n.Props == nil {
			n.Props = make(map[string]string)
		}
		for k, v := range cs {
			n.Props["css-"+k] = v
		}
	}
}

func (p *ProbeDriver) Apply(a probe.Action) error {
	if !p.loaded {
		return fmt.Errorf("web probe 未 Load")
	}
	if a.Kind == "wait" {
		if a.Ms > 0 {
			time.Sleep(time.Duration(a.Ms) * time.Millisecond)
		}
		return nil
	}
	// native 名须与场景树 Node.Handlers 的 key 一致（"onClick"/"onInput"/...）。
	native := nativeEventName(a.Kind)
	ev := FiredEvent{Name: native}
	switch a.Kind {
	case "click", "dblclick", "mousedown", "mouseup", "mousemove", "hover":
		ev.X, ev.Y = a.X, a.Y
	case "input", "change":
		ev.Value = a.Value
	case "scroll":
		ev.ScrollTop, ev.ScrollLeft = a.Top, a.Left
	case "wheel":
		ev.X, ev.Y = a.X, a.Y
		ev.DeltaX, ev.DeltaY = a.DeltaX, a.DeltaY
	case "drag":
		ev.X, ev.Y = a.X, a.Y
		ev.DeltaX, ev.DeltaY = a.ToX-a.X, a.ToY-a.Y
	case "longpress":
		ev.X, ev.Y = a.X, a.Y
	case "key", "keydown", "keyup":
		ev.Key = a.Value
		ev.Mods = parseMods(a.Mods)
	default:
		return fmt.Errorf("web 后端不支持动作 %q", a.Kind)
	}
	// 定位节点：node_id（gx-name 或数字 ID）优先，否则按坐标命中 memDriver。
	nodeID := p.resolveNode(a)
	if nodeID == 0 {
		return fmt.Errorf("web 动作 %q 未定位到节点", a.Kind)
	}
	ev.NodeID = nodeID
	if !p.w.FireEvent(ev) {
		return fmt.Errorf("web 事件 %q 派发失败（节点无 handler）", a.Kind)
	}
	// 事件回投后 handler 可能写 signal → host 重绘；Web 由 gxapp 驱动，
	// here 直接重新 Draw 以捕获最新镜像（memDriver 场景下等价）。
	return p.w.Draw(p.root)
}

func (p *ProbeDriver) resolveNode(a probe.Action) gxscene.NodeID {
	if a.NodeID != "" {
		// 数字 ID
		if id, err := strconv.ParseUint(a.NodeID, 10, 64); err == nil {
			return gxscene.NodeID(id)
		}
		// 阶段 3：支持属性选择器 key=value（class=/data-action=/data-index=
		// /gx-name=/text= 等），与 Skia/Rust/GPUI 语义对齐。
		if key, value, ok := probe.ParseSelector(a.NodeID); ok {
			for id, m := range p.w.nodes {
				switch strings.ToLower(key) {
				case "id":
					if strconv.FormatUint(uint64(id), 10) == value {
						return id
					}
				case "text":
					if m.text == value {
						return id
					}
				default:
					if m.attrs[key] == value {
						return id
					}
				}
			}
		} else {
			// gx-name 裸串：遍历镜像找 attrs["gx-name"]
			for id, m := range p.w.nodes {
				if m.attrs["gx-name"] == a.NodeID || m.attrs["text"] == a.NodeID {
					return id
				}
			}
		}
	}
	// 按坐标命中 memDriver 元素
	if a.X != 0 || a.Y != 0 {
		var best gxscene.NodeID
		var bestArea float32
		for id, m := range p.w.nodes {
			x, y, w, h, ok := p.d.Rect(m.elem)
			if ok && a.X >= float64(x) && a.X <= float64(x+w) && a.Y >= float64(y) && a.Y <= float64(y+h) {
				area := w * h
				if area <= bestArea || bestArea == 0 {
					best, bestArea = id, area
				}
			}
		}
		return best
	}
	return 0
}

func parseMods(s string) uint8 {
	var m uint8
	if s == "ctrl" {
		m |= uint8(gxscene.ModCtrl)
	}
	if s == "shift" {
		m |= uint8(gxscene.ModShift)
	}
	return m
}

// nativeEventName 把探针动作的规范名转成 JSX 原生事件名（Node.Handlers 的 key）。
func nativeEventName(kind string) string {
	switch kind {
	case "hover", "mousemove":
		return "onMouseMove"
	case "mousedown":
		return "onMouseDown"
	case "mouseup":
		return "onMouseUp"
	case "key":
		return "onKeyDown"
	case "keydown":
		return "onKeyDown"
	case "keyup":
		return "onKeyUp"
	default:
		if len(kind) > 0 {
			return "on" + string(kind[0]-32) + kind[1:]
		}
		return kind
	}
}
