package rustbackend

// offscreen_driver.go：Rust/wgpu 后端的 GPU Offscreen 实现（probe.AppDriver）。
//
// 与同目录 probe_driver.go（结构观测、Screenshot=false）不同，本驱动专做
// **真实 GPU 离屏渲染 + 像素回读**：
//   - LoadApp 走 gxapp.OpenWith + app.Render(build) 完整生命周期（组件副作用、
//     signal/effect、响应式接线全部发生），拿真实 app 的场景树；
//   - Snapshot 把场景树按 GRX 二进制协议序列化 → Rust Renderer 构建真实 GpuFrame
//     （布局/文本整形/纹理上传）→ gx_gpu::Offscreen 走真实 wgpu+WGSL 管线渲染到
//     离屏 texture → copy_texture_to_buffer 回读 RGBA8888；
//   - 无 GPU adapter 时 Rust 明确返回错误码 2，不静默回退 CPU——CPU 通过不代表
//     GPU 正确，故本驱动只声明 gpu-offscreen 一种模式。
//
// 与 Skia CPU 离屏分别测试、互不替代。

import (
	"encoding/json"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"os"
	"path/filepath"
	"time"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/probe"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// gpuNodeBox 是 Rust gx_offscreen_node_boxes 导出的单个节点布局盒。
// id 即 gxscene.NodeID（GRX3 帧直传的 node_id）。
type gpuNodeBox struct {
	ID uint64  `json:"id"`
	X  float64 `json:"x"`
	Y  float64 `json:"y"`
	W  float64 `json:"w"`
	H  float64 `json:"h"`
}

type gpuBoxesJSON struct {
	W       float64      `json:"w"`
	H       float64      `json:"h"`
	TextOps int          `json:"text_ops"`
	Boxes   []gpuNodeBox `json:"boxes"`
}

// GPUProbeDriver 实现 probe.AppDriver（GPU 离屏）。
type GPUProbeDriver struct {
	app       *gxapp.App
	root      *gxscene.Node
	blueprint *probe.AppBlueprint
	cfg       probe.OffscreenConfig
	frames    int
	loaded    bool
	boxes     map[gxscene.NodeID]probe.Rect // 上次 Snapshot 从 GPU 管线导出的全节点绝对坐标
	textOps   int                           // 最近一帧文字绘制指令数（uid Trace 观测面）
	hitCount  int                           // 最近一帧布局盒数（等价 Skia Hits 计数）
	pipelines int                           // GPU 管线活动次数（prepare/draw），等价 Skia Frames()
}

func NewGPUProbeDriver() *GPUProbeDriver { return &GPUProbeDriver{} }

func (p *GPUProbeDriver) Name() string { return "rust-gpu-offscreen" }

func (p *GPUProbeDriver) Capabilities() probe.Capabilities {
	return probe.Capabilities{
		Backend: "rust-gpu-offscreen", Screenshot: true, Tree: true, Layout: true,
		Click: true, Input: true, Scroll: true, Key: true, Focus: false,
		Notes:    "真实 wgpu+WGSL GPU 离屏渲染 + readback；无 adapter 明确报错不回退 CPU",
		Headless: true, Offscreen: true, AppLoading: true, Readback: true,
		RenderModes: []probe.RenderMode{probe.RenderModeGPUOffscreen},
		Unsupported: []string{
			"cpu-raster: 本驱动专做 GPU 离屏；CPU 用 Skia 后端，两者分别测试不互替",
			"native-window: 本驱动无窗口；真实窗口路径用标准 rust backend",
		},
	}
}

// Load 兼容 probe.Driver：接受声明式场景树根（不经 gxapp 生命周期）。
func (p *GPUProbeDriver) Load(root *gxscene.Node, width, height int) error {
	if width <= 0 {
		width = 800
	}
	if height <= 0 {
		height = 600
	}
	if !offscreenAvailable() {
		return fmt.Errorf("GPU Offscreen 不可用：无 GPU adapter（不回退 CPU）")
	}
	if p.app != nil {
		_ = p.app.Close()
		p.app = nil
	}
	p.root, p.cfg, p.loaded = root, probe.OffscreenConfig{Width: width, Height: height, Mode: probe.RenderModeGPUOffscreen}, true
	p.frames = 0
	return nil
}

// LoadApp 走 gxapp 完整生命周期装载真实 app，取其场景树根。
func (p *GPUProbeDriver) LoadApp(blueprint *probe.AppBlueprint, cfg probe.OffscreenConfig) error {
	if blueprint == nil || blueprint.Build == nil {
		return fmt.Errorf("GPU offscreen: blueprint/Build 为空")
	}
	cfg = cfg.Normalize()
	if cfg.Mode == "" {
		cfg.Mode = probe.RenderModeGPUOffscreen
	}
	if cfg.Mode != probe.RenderModeGPUOffscreen {
		return fmt.Errorf("GPU offscreen: 仅支持 gpu-offscreen，收到 %q", cfg.Mode)
	}
	if blueprint.Kind == "tui" || blueprint.UnsupportedReason != "" {
		return fmt.Errorf("GPU offscreen: 应用 %q 不支持: %s", blueprint.Name, blueprint.UnsupportedReason)
	}
	if !offscreenAvailable() {
		return fmt.Errorf("GPU Offscreen 不可用：无 GPU adapter（不回退 CPU）")
	}

	wcfg := gxapp.WindowConfig{Title: blueprint.Title, Width: cfg.Width, Height: cfg.Height, Backend: "headless"}
	app, err := gxapp.OpenWith(wcfg, &gxapp.HeadlessWindow{})
	if err != nil {
		return fmt.Errorf("GPU offscreen OpenWith: %w", err)
	}
	if err := app.Render(blueprint.Build); err != nil {
		_ = app.Close()
		return fmt.Errorf("GPU offscreen Render(%q): %w", blueprint.Name, err)
	}
	if p.app != nil {
		_ = p.app.Close()
	}
	p.app = app
	p.root = app.Instance().Root()
	p.blueprint = blueprint
	p.cfg = cfg
	p.frames = 0
	p.loaded = true
	return nil
}

func (p *GPUProbeDriver) syncRoot() {
	if p.app != nil {
		if inst := p.app.Instance(); inst != nil {
			p.root = inst.Root()
		}
	}
}

// exportBoxes 从真实 GPU 离屏管线导出全节点布局盒（含 x/y 绝对坐标），
// 缓存到 p.boxes 供 boxProvider 反查。与 Skia CPU 的 Hits 观测面同源语义。
// 无 adapter / 布局未就绪时保持空缓存，boxProvider 回退到 MeasuredSize（仅 w/h）。
func (p *GPUProbeDriver) exportBoxes() {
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
		return
	}
	dpr := p.cfg.Determinism.DPR
	if dpr <= 0 {
		dpr = 1
	}
	raw := offscreenNodeBoxes(frame, w, h, dpr)
	if raw == "" {
		return
	}
	var parsed gpuBoxesJSON
	if err := json.Unmarshal([]byte(raw), &parsed); err != nil {
		return
	}
	m := make(map[gxscene.NodeID]probe.Rect, len(parsed.Boxes))
	for _, b := range parsed.Boxes {
		m[gxscene.NodeID(b.ID)] = probe.Rect{X: b.X, Y: b.Y, W: b.W, H: b.H}
	}
	p.boxes = m
	p.textOps = parsed.TextOps
	p.hitCount = len(parsed.Boxes)
	p.pipelines++
}

func (p *GPUProbeDriver) boxProvider() probe.BoxProvider {
	return func(id gxscene.NodeID) (probe.Rect, probe.Rect, bool, bool) {
		// 优先用 GPU 管线导出的绝对坐标（x/y/w/h 齐全，与 Skia Hits 同口径）。
		if r, ok := p.boxes[id]; ok {
			return r, probe.Rect{}, false, true
		}
		// 回退：仅实测尺寸（x/y 未知），保持旧行为不变差。
		if m, ok := gxscene.MeasuredSize(id); ok {
			return probe.Rect{W: m.W, H: m.H}, probe.Rect{}, false, true
		}
		return probe.Rect{}, probe.Rect{}, false, false
	}
}

// renderPixels 序列化当前场景树，走真实 GPU 离屏渲染并回读 RGBA8888。
func (p *GPUProbeDriver) renderPixels() ([]byte, error) {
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
		return nil, fmt.Errorf("GPU offscreen 序列化失败: %w", err)
	}
	dpr := p.cfg.Determinism.DPR
	if dpr <= 0 {
		dpr = 1
	}
	rgba, rc := offscreenRenderScene(frame, w, h, dpr)
	if rc != 0 {
		if rc == 2 {
			return nil, fmt.Errorf("GPU Offscreen 不可用：无 GPU adapter（错误码 2，不回退 CPU）")
		}
		return nil, fmt.Errorf("GPU offscreen 渲染失败: 错误码 %d", rc)
	}
	p.frames++
	p.pipelines++
	return rgba, nil
}

// writePNG 把 RGBA8888 编码为 PNG（透明合成白底，与 Skia CPU 后端同口径）。
func (p *GPUProbeDriver) writePNG(path string, rgba []byte, w, h int) error {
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

func (p *GPUProbeDriver) Snapshot(opts probe.SnapshotOpts) (*probe.Snapshot, error) {
	if !p.loaded {
		return nil, fmt.Errorf("GPU offscreen 未 Load")
	}
	w, h := p.cfg.Width, p.cfg.Height
	snap := &probe.Snapshot{
		Backend: "rust-gpu-offscreen", Mode: probe.RenderModeGPUOffscreen,
		Viewport: probe.Rect{W: float64(w), H: float64(h)},
	}
	if opts.WithTree {
		// 先从当前 GPU 管线导出全节点绝对坐标，再建树——顺序不能反，
		// 否则 boxProvider 拿到的是上一帧或空缓存，位置断言全落空。
		p.exportBoxes()
		snap.Tree = probe.BuildTree(p.root, p.boxProvider(), opts.PropsLimit)
	}
	// Trace/Resources 与 Skia CPU 观测面一致：从同帧导出数据投影。
	if tr, err := p.Trace(); err == nil {
		snap.Trace = tr
	}
	if rs, err := p.Resources(); err == nil {
		snap.Resources = rs
	}
	if opts.Screenshot {
		rgba, err := p.renderPixels()
		if err != nil {
			return snap, err
		}
		path := opts.PNGPath
		if path == "" {
			path = filepath.Join(os.TempDir(), fmt.Sprintf("gox-gpu-offscreen-%d.png", time.Now().UnixNano()))
		}
		if err := p.writePNG(path, rgba, w, h); err != nil {
			return snap, err
		}
		snap.PNGPath = path
		if sha, err := probe.Sha256File(path); err == nil {
			snap.PNGSha256 = sha
		}
	}
	snap.Frames = p.frames
	return snap, nil
}

// Apply 在 Go 侧按场景树派发事件（与 rust probe_driver 一致），验证 handler 逻辑。
// 真实 GPU 输入走窗口 dispatch，本驱动不伪装原生输入；事件后重渲染由下次 Snapshot 触发。
// findNodeAtPointGPU 用 GPU 管线导出的绝对坐标（p.boxes）定位坐标处的最内层节点。
// 与 Skia Hits 命中同口径：找所有包含 (x,y) 的盒中面积最小者，再按 NodeID 回查场景节点。
// p.boxes 为空时回退到 MeasuredSize 遍历定位（旧行为）。
func (p *GPUProbeDriver) findNodeAtPointGPU(x, y float64) *gxscene.Node {
	p.syncRoot()
	var bestID gxscene.NodeID
	var bestArea float64
	for id, r := range p.boxes {
		if r.W <= 0 || r.H <= 0 {
			continue
		}
		if x >= r.X && x <= r.X+r.W && y >= r.Y && y <= r.Y+r.H {
			area := r.W * r.H
			if bestArea == 0 || area < bestArea {
				bestArea = area
				bestID = id
			}
		}
	}
	if bestArea > 0 {
		return findNodeBySelector(p.root, bestID.String())
	}
	return findNodeAtPoint(p.root, x, y)
}

func (p *GPUProbeDriver) Apply(a probe.Action) error {
	if !p.loaded {
		return fmt.Errorf("GPU offscreen 未 Load")
	}
	if a.Kind == "resize" {
		return p.Resize(a.W, a.H)
	}
	if a.Kind == "wait_idle" {
		return p.WaitIdle()
	}
	// 坐标动作前先从 GPU 管线导出最新布局盒，保证命中定位与真实渲染同帧。
	if a.X != 0 || a.Y != 0 {
		p.exportBoxes()
	}
	p.syncRoot()
	node := findNodeBySelector(p.root, a.NodeID)
	if node == nil && (a.X != 0 || a.Y != 0) {
		node = p.findNodeAtPointGPU(a.X, a.Y)
	}
	if node == nil {
		return fmt.Errorf("GPU offscreen 动作 %q 未定位节点", a.Kind)
	}
	native := nativeName(a.Kind)
	se := gxscene.NewSyntheticEvent(native, node, nil)
	se.X, se.Y = a.X, a.Y
	se.SetData(gxscene.EventFieldValue, a.Value)
	if !node.DispatchBubble(native, gxscene.EventContext{Synthetic: se}) {
		return fmt.Errorf("GPU offscreen 事件 %q 未被消费", native)
	}
	return nil
}

func (p *GPUProbeDriver) Trace() (*probe.RenderTrace, error) {
	if !p.loaded {
		return nil, fmt.Errorf("GPU offscreen 未 Load")
	}
	// text_ops 来自 gx_offscreen_node_boxes 同帧导出（DisplayList.texts.len()），
	// 与 Skia DrawLog 的 text 指令计数同口径——验证文字确实进入渲染管线。
	// Rust 侧未逐条导出文本内容，这里按计数投影为等量 text 指令占位。
	ops := make([]probe.DrawOpTrace, 0, p.textOps)
	for i := 0; i < p.textOps; i++ {
		ops = append(ops, probe.DrawOpTrace{Kind: "text"})
	}
	frame := probe.FrameTrace{
		Index: p.frames - 1, OpCount: p.textOps, HitCount: p.hitCount, Ops: ops,
	}
	return &probe.RenderTrace{
		Backend: "rust-gpu-offscreen", Mode: probe.RenderModeGPUOffscreen,
		Frames: []probe.FrameTrace{frame},
	}, nil
}

func (p *GPUProbeDriver) Resources() (*probe.ResourceStats, error) {
	if !p.loaded {
		return nil, fmt.Errorf("GPU offscreen 未 Load")
	}
	return &probe.ResourceStats{FramesDrawn: p.pipelines}, nil
}

// Reload 走真实 app.Render(build) 全量重建场景树（teardownTree + 新树），
// 复现桌面主题切换/Run/拖拽分隔条那条全量重建路径，供 popover 锚点自洽测试。
func (p *GPUProbeDriver) Reload() error {
	if !p.loaded || p.app == nil || p.blueprint == nil {
		return fmt.Errorf("GPU offscreen 未 LoadApp")
	}
	if err := p.app.Render(p.blueprint.Build); err != nil {
		return err
	}
	p.syncRoot()
	return nil
}

func (p *GPUProbeDriver) Resize(width, height int) error {
	if width <= 0 || height <= 0 {
		return fmt.Errorf("GPU offscreen 非法尺寸 %dx%d", width, height)
	}
	p.cfg.Width, p.cfg.Height = width, height
	p.frames = 0
	return nil
}

func (p *GPUProbeDriver) WaitIdle() error { return nil }

func (p *GPUProbeDriver) Close() error {
	if p.app != nil {
		_ = p.app.Close()
		p.app = nil
	}
	p.loaded = false
	return nil
}

var _ probe.AppDriver = (*GPUProbeDriver)(nil)
