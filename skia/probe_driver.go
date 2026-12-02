package skia

// probe_driver.go：Skia 离屏后端对 AI 探针协议（gox-core/runtime/probe）的实现。
//
// Skia 是三端里能力最完整的后端：headless 生命周期、Pixels() 原始 RGBA、
// DrawLog/Hits 观测面、20+ 事件注入。本文件把它们接到统一 Driver 接口，
// 让 CLI/AI 用同一套命令观察与测试 UI，无需关心后端细节。

import (
	"fmt"
	"image"
	"image/color"
	"image/png"
	"os"
	"path/filepath"
	"time"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

// ProbeDriver 实现 probe.Driver。持有 headless Skia Window 与最近一次场景树。
type ProbeDriver struct {
	w       *Window
	root    *gxscene.Node
	width   int
	height  int
	loaded  bool

	// Offscreen 真实应用会话（仅 LoadApp 路径填充；声明式 Load 保持 nil）。
	app *gxapp.App
	off *offscreenApp
}

// NewProbeDriver 创建一个 Skia 探针驱动（尚未 Open）。
func NewProbeDriver() *ProbeDriver { return &ProbeDriver{} }

func (p *ProbeDriver) Name() string { return "skia" }

func (p *ProbeDriver) Capabilities() probe.Capabilities {
	return probe.Capabilities{
		Backend: "skia", Screenshot: true, Tree: true, Layout: true,
		Click: true, Input: true, Scroll: true, Key: true, Focus: true,
		Notes: "CPU 离屏光栅：像素级截图 + DrawLog/Hits 树布局 + 全量事件注入 + 真实 app LoadApp",
		Headless: true, Offscreen: true, AppLoading: true, Readback: true,
		RenderModes: []probe.RenderMode{probe.RenderModeCPURaster},
		Unsupported: []string{
			"gpu-offscreen: Skia raster 后端为 CPU 软件光栅，不冒充 GPU 离屏；GPU 用 wgpu 后端验证",
		},
	}
}

func (p *ProbeDriver) Load(root *gxscene.Node, width, height int) error {
	if width <= 0 {
		width = 800
	}
	if height <= 0 {
		height = 600
	}
	w := NewWindow()
	cfg := gxapp.WindowConfig{Title: "gox-probe", Width: width, Height: height}
	if err := w.Open(cfg); err != nil {
		return fmt.Errorf("skia probe Open: %w", err)
	}
	if err := w.Draw(root); err != nil {
		w.Close()
		return fmt.Errorf("skia probe Draw: %w", err)
	}
	if p.w != nil || p.app != nil {
		p.closeSession()
	}
	p.w, p.root = w, root
	p.width, p.height, p.loaded = width, height, true
	return nil
}

func (p *ProbeDriver) Close() error {
	if p.w == nil && p.app == nil {
		return nil
	}
	p.closeSession()
	return nil
}

// redraw 在交互后重绘（handler 可能通过 signal 更新场景树）。
func (p *ProbeDriver) redraw() error {
	if !p.loaded {
		return fmt.Errorf("skia probe 未 Load")
	}
	return p.w.Draw(p.root)
}

// boxProvider 从最近一帧 Hits 构造 probe.BoxProvider（按节点 ID 查布局盒）。
func (p *ProbeDriver) boxProvider() probe.BoxProvider {
	hits := p.w.Hits()
	byID := make(map[gxscene.NodeID]HitBox, len(hits))
	for _, h := range hits {
		if h.Node != nil {
			byID[h.Node.ID] = h
		}
	}
	return func(id gxscene.NodeID) (probe.Rect, probe.Rect, bool, bool) {
		h, ok := byID[id]
		if !ok {
			return probe.Rect{}, probe.Rect{}, false, false
		}
		box := probe.Rect{X: float64(h.X), Y: float64(h.Y), W: float64(h.W), H: float64(h.H)}
		clip := probe.Rect{X: float64(h.ClipX), Y: float64(h.ClipY), W: float64(h.ClipW), H: float64(h.ClipH)}
		return box, clip, h.HasClip, true
	}
}

func (p *ProbeDriver) Snapshot(opts probe.SnapshotOpts) (*probe.Snapshot, error) {
	if !p.loaded {
		return nil, fmt.Errorf("skia probe 未 Load")
	}
	p.syncRoot()
	snap := &probe.Snapshot{Backend: "skia", Viewport: probe.Rect{W: float64(p.width), H: float64(p.height)}, Frames: p.w.Frames()}
	if p.off != nil {
		snap.Mode = probe.RenderModeCPURaster
		if tr, err := p.Trace(); err == nil {
			snap.Trace = tr
		}
		if rs, err := p.Resources(); err == nil {
			snap.Resources = rs
		}
	}
	if opts.WithTree {
		snap.Tree = probe.BuildTree(p.root, p.boxProvider(), opts.PropsLimit)
	}
	if opts.Screenshot {
		path := opts.PNGPath
		if path == "" {
			path = filepath.Join(os.TempDir(), fmt.Sprintf("gox-probe-skia-%d.png", time.Now().UnixNano()))
		}
		if err := p.writePNG(path); err != nil {
			snap.Error = fmt.Sprintf("截图失败: %v", err)
			return snap, err
		}
		snap.PNGPath = path
		if sha, err := probe.Sha256File(path); err == nil {
			snap.PNGSha256 = sha
		}
	}
	return snap, nil
}

// writePNG 把 Pixels() 的 RGBA8888 编码成 PNG，透明像素合成到白底。
func (p *ProbeDriver) writePNG(path string) error {
	rgba := p.w.Pixels()
	if len(rgba) < p.width*p.height*4 {
		return fmt.Errorf("像素缓冲不足: got %d want %d", len(rgba), p.width*p.height*4)
	}
	img := image.NewRGBA(image.Rect(0, 0, p.width, p.height))
	copy(img.Pix, rgba[:p.width*p.height*4])
	out := image.NewRGBA(image.Rect(0, 0, p.width, p.height))
	for y := 0; y < p.height; y++ {
		for x := 0; x < p.width; x++ {
			s := img.RGBAAt(x, y)
			a := float64(s.A) / 255.0
			r := float64(s.R)*a + 255*(1-a)
			g := float64(s.G)*a + 255*(1-a)
			b := float64(s.B)*a + 255*(1-a)
			out.Set(x, y, color.RGBA{uint8(r), uint8(g), uint8(b), 255})
		}
	}
	if err := os.MkdirAll(filepath.Dir(path), 0755); err != nil {
		return err
	}
	f, err := os.Create(path)
	if err != nil {
		return err
	}
	defer f.Close()
	return png.Encode(f, out)
}

func (p *ProbeDriver) Apply(a probe.Action) error {
	if !p.loaded {
		return fmt.Errorf("skia probe 未 Load")
	}
	switch a.Kind {
	case "wait":
		if a.Ms > 0 {
			time.Sleep(time.Duration(a.Ms) * time.Millisecond)
		}
		return nil
	case "longpress":
		// 真实按下→等待→抬起，走窗口坐标链路。
		p.w.Mouse("onMouseDown", float32(a.X), float32(a.Y), 0)
		if a.Ms > 0 {
			time.Sleep(time.Duration(a.Ms) * time.Millisecond)
		}
		p.w.Mouse("onMouseUp", float32(a.X), float32(a.Y), 0)
		return p.redraw()
	case "drag":
		tx, ty := a.X+a.DeltaX, a.Y+a.DeltaY
		if a.ToX != 0 || a.ToY != 0 {
			tx, ty = a.ToX, a.ToY
		}
		p.w.Mouse("onMouseDown", float32(a.X), float32(a.Y), 0)
		p.w.Mouse("onMouseMove", float32(tx), float32(ty), 0)
		p.w.Mouse("onMouseUp", float32(tx), float32(ty), 0)
		return p.redraw()
	case "click", "dblclick":
		native := "onClick"
		if a.Kind == "dblclick" {
			native = "onDblClick"
		}
		if a.NodeID != "" {
			// 选择器模式：定位节点后下钻到真正持有 handler 的后代（与 Rust/GPUI 同语义）。
			n := p.findNode(a.NodeID)
			if n == nil {
				return fmt.Errorf("%s 选择器 %q 未定位节点", a.Kind, a.NodeID)
			}
			se := gxscene.NewSyntheticEvent(native, n, nil)
			se.X, se.Y = a.X, a.Y
			if !probe.DispatchDeepest(n, native, gxscene.EventContext{Synthetic: se}) {
				return fmt.Errorf("%s 选择器 %q 未命中 handler", a.Kind, a.NodeID)
			}
			return p.redraw()
		}
		var fired bool
		if a.Kind == "click" {
			fired = p.w.Click(float32(a.X), float32(a.Y))
		} else {
			fired = p.w.DblClick(float32(a.X), float32(a.Y))
		}
		if !fired {
			return fmt.Errorf("%s(%.0f,%.0f) 未命中节点", a.Kind, a.X, a.Y)
		}
	case "hover", "mousemove":
		p.w.Mouse("onMouseMove", float32(a.X), float32(a.Y), 0)
	case "mousedown":
		p.w.Mouse("onMouseDown", float32(a.X), float32(a.Y), 0)
	case "mouseup":
		p.w.Mouse("onMouseUp", float32(a.X), float32(a.Y), 0)
	case "input", "change":
		return p.applyInput(a)
	case "scroll":
		return p.applyScroll(a)
	case "wheel":
		p.w.Wheel(float32(a.X), float32(a.Y), a.DeltaX, a.DeltaY, 0)
	case "key", "keydown", "keyup":
		return p.applyKey(a)
	case "focus":
		if a.NodeID == "" {
			return fmt.Errorf("focus 需要 node_id")
		}
		id, err := parseNodeID(a.NodeID)
		if err != nil {
			return err
		}
		p.w.Focus(id)
	case "resize":
		return p.Resize(a.W, a.H)
	case "wait_idle":
		return p.WaitIdle()
	default:
		return fmt.Errorf("skia 后端不支持动作 %q", a.Kind)
	}
	return p.redraw()
}

func (p *ProbeDriver) applyInput(a probe.Action) error {
	n := p.findNode(a.NodeID)
	if n == nil && a.X != 0 || a.Y != 0 {
		n = p.w.HitTest(float32(a.X), float32(a.Y))
	}
	if n == nil {
		return fmt.Errorf("input 目标节点未找到 (node_id=%q)", a.NodeID)
	}
	name := "onInput"
	if a.Kind == "change" {
		name = "onChange"
	}
	if !p.w.Input(n, name, a.Value) {
		return fmt.Errorf("input 派发失败: 节点无 %s handler", name)
	}
	return nil
}

func (p *ProbeDriver) applyScroll(a probe.Action) error {
	n := p.findNode(a.NodeID)
	if n == nil {
		n = p.w.HitTest(float32(a.X), float32(a.Y))
	}
	if n == nil {
		return fmt.Errorf("scroll 目标节点未找到")
	}
	if !p.w.Scroll(n, a.Top, a.Left) {
		return fmt.Errorf("scroll 派发失败: 节点无 onScroll handler")
	}
	return nil
}

func (p *ProbeDriver) applyKey(a probe.Action) error {
	n := p.findNode(a.NodeID)
	if n == nil {
		n = p.w.HitTest(float32(a.X), float32(a.Y))
	}
	if n == nil {
		return fmt.Errorf("key 目标节点未找到")
	}
	name := "onKeyDown"
	if a.Kind == "keyup" {
		name = "onKeyUp"
	}
	mods := gxscene.Modifier(0)
	if a.Mods == "ctrl" {
		mods = gxscene.ModCtrl
	}
	if !p.w.Key(n, name, a.Value, mods) {
		return fmt.Errorf("key 派发失败: 节点无 %s handler", name)
	}
	return nil
}

// findNode 按选择器从场景树查找：gx-name/id/text/class=/data-action=/data-index=。
// 阶段 3：统一委托给 core 的选择器实现，与 Rust/GPUI 语义一致。
func (p *ProbeDriver) findNode(selector string) *gxscene.Node {
	return probe.FindSceneNode(p.root, selector)
}

func parseNodeID(s string) (gxscene.NodeID, error) {
	var id gxscene.NodeID
	if _, err := fmt.Sscanf(s, "%d", &id); err != nil || id <= 0 {
		return 0, fmt.Errorf("非法 node_id %q", s)
	}
	return id, nil
}
