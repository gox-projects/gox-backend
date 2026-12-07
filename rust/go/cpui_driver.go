//go:build gox_cpui

package rustbackend

// cpui_driver.go：CPUI CPU 离屏后端（形态 A，与 DEEIX-AI/cpui 表现一致）。
//
// 完全模仿 offscreen_driver.go 的 GPUProbeDriver，唯一差别在末端光栅化：
//   - 几何链路同源：LoadApp → app 生命周期 → 场景树 → SerializeFrameBin →
//     Rust Renderer::apply_frame/prepare 产出与 GPU 版逐指令一致的 GpuFrame；
//   - 光栅化走 gx_offscreen_render_scene_cpu（gox_render_cpu 桥接 cpui-render
//     原生 API），而非 wgpu+WGSL。文本用 CPUI 的 HarfRust/Skrifa 整形与字形光栅。
//
// 定位：这是 GoX 的 CPU 后端实现（app.Backend 语义的离屏 probe 形态），
// 让无 GPU 环境也能真实出图；同时提供与 GPU 后端的同场景对照能力，
// 用于验收「CPUI 桥接表现一致」。CPUI 与 glyphon 字体度量不同，文本不做
// 逐像素对齐承诺，但图元/布局/clip/纹理口径与 GPU 版同源。

import (
	"fmt"
	"image"
	"image/color"
	"image/png"
	"os"
	"path/filepath"
	"time"

	app "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/probe"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// CPUIProbeDriver 实现 probe.AppDriver：CPUI 纯 CPU 离屏渲染。
type CPUIProbeDriver struct {
	app       *app.App
	root      *scene.Node
	blueprint *probe.AppBlueprint
	cfg       probe.OffscreenConfig
	frames    int
	pipelines int
	loaded    bool
}

func NewCPUIProbeDriver() *CPUIProbeDriver { return &CPUIProbeDriver{} }

func (p *CPUIProbeDriver) Name() string { return "rust-cpui-offscreen" }

func (p *CPUIProbeDriver) Capabilities() probe.Capabilities {
	return probe.Capabilities{
		Backend: "rust-cpui-offscreen", Screenshot: true, Tree: true, Layout: true,
		Click: true, Input: true, Scroll: true, Key: true, Focus: false,
		Keyboard: true, Mouse: true, GPU: false, PixelReadback: true,
		Touch: false, IME: false, NativeWindow: false,
		InputPath: "synthetic-tree",
		Notes:     "CPUI(cpui-render) 纯 CPU 离屏，与 DEEIX-AI/cpui 表现一致；与 GPU 同源几何链路可对照",
		Headless:  true, Offscreen: true, AppLoading: true, Readback: true,
		RenderModes: []probe.RenderMode{probe.RenderModeCPURaster},
		Unsupported: []string{
			"gpu-raster: 本驱动专做 CPUI CPU 光栅；GPU 用 rust-gpu-offscreen 驱动",
			"text-pixel-parity: CPUI(HarfRust) 与 GPU(glyphon) 字体度量不同，文本不承诺逐像素一致",
			"native-window: 本驱动无窗口；真实窗口路径用标准 rust backend",
			"native-input: Apply 走 synthetic-tree，未经过原生坐标→命中→事件转换",
			"touch: 离屏驱动未接入触摸输入转换",
			"ime: 离屏驱动未接入输入法",
		},
	}
}

// Load 接受声明式场景树根（不经 app 生命周期），与 GPU 版同签名。
func (p *CPUIProbeDriver) Load(root *scene.Node, width, height int) error {
	if width <= 0 {
		width = 800
	}
	if height <= 0 {
		height = 600
	}
	if p.app != nil {
		_ = p.app.Close()
		p.app = nil
	}
	p.root = root
	p.cfg = probe.OffscreenConfig{Width: width, Height: height, Mode: probe.RenderModeCPURaster}
	p.frames = 0
	p.loaded = true
	return nil
}

// LoadApp 走 app 完整生命周期装载真实应用，取场景树根（与 GPU 版逐行同源）。
func (p *CPUIProbeDriver) LoadApp(blueprint *probe.AppBlueprint, cfg probe.OffscreenConfig) error {
	if blueprint == nil || blueprint.Build == nil {
		return fmt.Errorf("CPUI offscreen: blueprint/Build 为空")
	}
	cfg = cfg.Normalize()
	if cfg.Mode == "" {
		cfg.Mode = probe.RenderModeCPURaster
	}
	if blueprint.Kind == "tui" || blueprint.UnsupportedReason != "" {
		return fmt.Errorf("CPUI offscreen: 应用 %q 不支持: %s", blueprint.Name, blueprint.UnsupportedReason)
	}

	wcfg := app.WindowConfig{Title: blueprint.Title, Width: cfg.Width, Height: cfg.Height, Backend: "headless"}
	a, err := app.OpenWith(wcfg, &app.HeadlessWindow{})
	if err != nil {
		return fmt.Errorf("CPUI offscreen OpenWith: %w", err)
	}
	if err := a.Render(blueprint.Build); err != nil {
		_ = a.Close()
		return fmt.Errorf("CPUI offscreen Render(%q): %w", blueprint.Name, err)
	}
	if p.app != nil {
		_ = p.app.Close()
	}
	p.app = a
	p.root = a.Instance().Root()
	p.blueprint = blueprint
	p.cfg = cfg
	p.frames = 0
	p.loaded = true
	return nil
}

func (p *CPUIProbeDriver) syncRoot() {
	if p.app != nil {
		if inst := p.app.Instance(); inst != nil {
			p.root = inst.Root()
		}
	}
}

// renderPixels 序列化场景树 → CPUI CPU 离屏渲染 → RGBA8888。
func (p *CPUIProbeDriver) renderPixels() ([]byte, error) {
	p.syncRoot()
	w, h := p.cfg.Width, p.cfg.Height
	if w <= 0 {
		w = 800
	}
	if h <= 0 {
		h = 600
	}
	frame, err := SerializeFrameBin(p.root, uint32(w), uint32(h))
	if err != nil {
		return nil, fmt.Errorf("CPUI offscreen 序列化失败: %w", err)
	}
	dpr := p.cfg.Determinism.DPR
	if dpr <= 0 {
		dpr = 1
	}
	rgba, rc := offscreenRenderSceneCPU(frame, w, h, dpr)
	if rc != 0 {
		if rc == 2 {
			return nil, fmt.Errorf("CPUI prepare 需要 GPU adapter（错误码 2，几何链路同源）")
		}
		return nil, fmt.Errorf("CPUI offscreen 渲染失败: 错误码 %d", rc)
	}
	p.frames++
	p.pipelines++
	return rgba, nil
}

// renderPixelsGPU 用同一份场景树走 GPU 离屏，供一致性对照（不改变本驱动模式）。
func (p *CPUIProbeDriver) renderPixelsGPU() ([]byte, error) {
	p.syncRoot()
	w, h := p.cfg.Width, p.cfg.Height
	if w <= 0 {
		w = 800
	}
	if h <= 0 {
		h = 600
	}
	frame, err := SerializeFrameBin(p.root, uint32(w), uint32(h))
	if err != nil {
		return nil, err
	}
	dpr := p.cfg.Determinism.DPR
	if dpr <= 0 {
		dpr = 1
	}
	rgba, rc := offscreenRenderScene(frame, w, h, dpr)
	if rc != 0 {
		return nil, fmt.Errorf("GPU 对照渲染失败: 错误码 %d", rc)
	}
	return rgba, nil
}

// RenderGPU 返回同场景 GPU 离屏 RGBA8888（对照用；本驱动自身仍为 CPUI）。
func (p *CPUIProbeDriver) RenderGPU() ([]byte, error) { return p.renderPixelsGPU() }

// RenderCPU 返回本 CPUI 后端同场景 RGBA8888。
func (p *CPUIProbeDriver) RenderCPU() ([]byte, error) { return p.renderPixels() }

func (p *CPUIProbeDriver) writePNG(path string, rgba []byte, w, h int) error {
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	copy(img.Pix, rgba[:w*h*4])
	out := image.NewRGBA(image.Rect(0, 0, w, h))
	for y := 0; y < h; y++ {
		for x := 0; x < w; x++ {
			s := img.RGBAAt(x, y)
			a := float64(s.A) / 255.0
			out.Set(x, y, color.RGBA{
				uint8(float64(s.R)*a + 255*(1-a)),
				uint8(float64(s.G)*a + 255*(1-a)),
				uint8(float64(s.B)*a + 255*(1-a)), 255,
			})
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

func (p *CPUIProbeDriver) Snapshot(opts probe.SnapshotOpts) (*probe.Snapshot, error) {
	if !p.loaded {
		return nil, fmt.Errorf("CPUI offscreen 未 Load")
	}
	w, h := p.cfg.Width, p.cfg.Height
	snap := &probe.Snapshot{
		Backend: "rust-cpui-offscreen", Mode: probe.RenderModeCPURaster,
		Viewport: probe.Rect{W: float64(w), H: float64(h)},
	}
	if opts.WithTree {
		snap.Tree = probe.BuildTree(p.root, func(id scene.NodeID) (probe.Rect, probe.Rect, bool, bool) {
			if m, ok := scene.MeasuredSize(id); ok {
				return probe.Rect{W: m.W, H: m.H}, probe.Rect{}, false, true
			}
			return probe.Rect{}, probe.Rect{}, false, false
		}, opts.PropsLimit)
	}
	rgba, err := p.renderPixels()
	if err != nil {
		return snap, err
	}
	if opts.Screenshot {
		path := opts.PNGPath
		if path == "" {
			path = filepath.Join(os.TempDir(), fmt.Sprintf("gox-cpui-offscreen-%d.png", time.Now().UnixNano()))
		}
		if err := p.writePNG(path, rgba, w, h); err != nil {
			return snap, err
		}
		snap.PNGPath = path
		if sha, err := probe.Sha256File(path); err == nil {
			snap.PNGSha256 = sha
		}
	}
	if tr, err := p.Trace(); err == nil {
		snap.Trace = tr
	}
	if rs, err := p.Resources(); err == nil {
		snap.Resources = rs
	}
	snap.Frames = p.frames
	return snap, nil
}

func (p *CPUIProbeDriver) Apply(a probe.Action) error {
	if !p.loaded {
		return fmt.Errorf("CPUI offscreen 未 Load")
	}
	if a.Kind == "resize" {
		return p.Resize(a.W, a.H)
	}
	if a.Kind == "wait_idle" {
		return p.WaitIdle()
	}
	if a.Kind == "wait" {
		if a.Ms > 0 {
			time.Sleep(time.Duration(a.Ms) * time.Millisecond)
		}
		return nil
	}
	p.syncRoot()
	node := findNodeBySelector(p.root, a.NodeID)
	if node == nil && (a.X != 0 || a.Y != 0) {
		node = findNodeAtPoint(p.root, a.X, a.Y)
	}
	if node == nil {
		return fmt.Errorf("CPUI offscreen 动作 %q 未定位节点", a.Kind)
	}
	native := nativeName(a.Kind)
	se := scene.NewSyntheticEvent(native, node, nil)
	se.X, se.Y = a.X, a.Y
	se.SetData(scene.EventFieldValue, a.Value)
	if a.Kind == "drag" {
		se.SetData(scene.EventFieldDeltaX, a.ToX-a.X)
		se.SetData(scene.EventFieldDeltaY, a.ToY-a.Y)
	}
	if !probe.DispatchDeepest(node, native, scene.EventContext{Synthetic: se}) {
		return fmt.Errorf("CPUI offscreen 事件 %q 未被消费: %w", native, probe.ErrEventNotConsumed)
	}
	return nil
}

func (p *CPUIProbeDriver) Trace() (*probe.RenderTrace, error) {
	if !p.loaded {
		return nil, fmt.Errorf("CPUI offscreen 未 Load")
	}
	return &probe.RenderTrace{
		Backend: "rust-cpui-offscreen", Mode: probe.RenderModeCPURaster,
		Frames: []probe.FrameTrace{{Index: p.frames - 1}},
	}, nil
}

func (p *CPUIProbeDriver) Resources() (*probe.ResourceStats, error) {
	if !p.loaded {
		return nil, fmt.Errorf("CPUI offscreen 未 Load")
	}
	stats := &probe.ResourceStats{
		FramesDrawn: p.frames, FramesPresented: p.frames, PipelineOps: p.pipelines,
		TraceComplete: false,
	}
	stats.Normalize()
	return stats, nil
}

func (p *CPUIProbeDriver) Reload() error {
	if !p.loaded || p.app == nil || p.blueprint == nil {
		return fmt.Errorf("CPUI offscreen 未 LoadApp")
	}
	if err := p.app.Render(p.blueprint.Build); err != nil {
		return err
	}
	p.syncRoot()
	return nil
}

func (p *CPUIProbeDriver) Resize(width, height int) error {
	if width <= 0 || height <= 0 {
		return fmt.Errorf("CPUI offscreen 非法尺寸 %dx%d", width, height)
	}
	if p.app == nil {
		return fmt.Errorf("CPUI offscreen 未 LoadApp，无法 Resize")
	}
	win := p.app.Window()
	resizer, ok := win.(app.WindowResizer)
	if !ok {
		return fmt.Errorf("CPUI offscreen 窗口 %T 不支持 Resize", win)
	}
	if err := resizer.Resize(width, height); err != nil {
		return fmt.Errorf("CPUI offscreen 窗口 Resize: %w", err)
	}
	p.cfg.Width, p.cfg.Height = width, height
	p.frames = 0
	p.app.Update()
	if err := p.app.DrawNow(); err != nil {
		return fmt.Errorf("CPUI offscreen Resize 后重绘: %w", err)
	}
	p.syncRoot()
	return nil
}

func (p *CPUIProbeDriver) WaitIdle() error {
	if !p.loaded || p.app == nil {
		return fmt.Errorf("CPUI offscreen 未 LoadApp")
	}
	seen := false
	var prevChanged int
	round := 0
	probeFn := func() probe.IdleState {
		round++
		changed := p.app.Update()
		if err := p.app.DrawNow(); err != nil {
			return probe.IdleState{Err: err}
		}
		if lastErr := p.app.LastDrawError(); lastErr != nil {
			return probe.IdleState{Err: lastErr}
		}
		p.syncRoot()
		pending := changed
		warmup := round <= 2
		steady := seen && changed == prevChanged
		if warmup {
			pending = 1
			steady = false
		}
		prevChanged = changed
		seen = true
		unfinished := []string(nil)
		if (changed > 0 || warmup) && !steady {
			unfinished = append(unfinished, fmt.Sprintf("scene-update:%d nodes", changed))
		}
		return probe.IdleState{
			Version: uint64(changed), Pending: pending, Steady: steady, Unfinished: unfinished,
		}
	}
	if err := probe.WaitIdle(probeFn, probe.WaitIdleConfig{}); err != nil {
		return fmt.Errorf("CPUI offscreen WaitIdle: %w", err)
	}
	return nil
}

func (p *CPUIProbeDriver) Close() error {
	if p.app != nil {
		_ = p.app.Close()
		p.app = nil
	}
	p.loaded = false
	return nil
}

var _ probe.AppDriver = (*CPUIProbeDriver)(nil)
