package skia

// offscreen_driver.go：Skia 离屏后端对 probe.AppDriver 的实现。
//
// 设计要点（严格遵守 Offscreen 架构约束）：
//  1. LoadApp 走 gxapp.OpenWith(cfg, window) + app.Render(blueprint.Build)——
//     组件生命周期、signal/effect、首帧绘制全部走正常链路，不绕过、不 mock；
//  2. 复用 Window 的同一套 raster 绘制（Draw/renderCached），不为测试另写渲染；
//  3. 固定时钟注入（SetClock）保证动画/transition 截图可重复；
//  4. Trace/Resources 从真实 DrawLog/Hits/FrameCache 投影，不虚构数据；
//  5. CPU 软件光栅，像素可 readback（Pixels()）——明确声明为 cpu-raster，
//     不冒充 GPU 离屏。
//
// 依赖方向：skia → gxcore(app/probe/scene)，核心不反向依赖本包。

import (
	"fmt"
	"time"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/probe"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// offscreenApp 持有通过 gxapp 生命周期装载的真实应用。
type offscreenApp struct {
	app      *gxapp.App
	blueprint *probe.AppBlueprint
	cfg      probe.OffscreenConfig
}

// LoadApp 用真实 GX 应用的建树函数装载并绘制首帧。
//
// 完整链路：OpenWith 创建 window → app.Render(build) 内部 CreateRoot（组件
// effect/computed 登记）→ drawNow 首帧绘制 → bindReactive 响应式接线。
// 因此应用行为与桌面/正常窗口模式一致，不是为测试裁剪的假组件。
func (p *ProbeDriver) LoadApp(blueprint *probe.AppBlueprint, cfg probe.OffscreenConfig) error {
	if blueprint == nil {
		return fmt.Errorf("skia offscreen: blueprint 不能为 nil")
	}
	if blueprint.Build == nil {
		return fmt.Errorf("skia offscreen: 应用 %q 的 Build 函数为空", blueprint.Name)
	}
	cfg = cfg.Normalize()
	if cfg.Mode != probe.RenderModeCPURaster {
		return fmt.Errorf("skia offscreen: 本后端仅支持 cpu-raster，收到 %q", cfg.Mode)
	}
	if blueprint.Kind == "tui" || blueprint.UnsupportedReason != "" {
		return fmt.Errorf("skia offscreen: 应用 %q 不支持 GX 离屏渲染: %s",
			blueprint.Name, blueprint.UnsupportedReason)
	}

	// 关闭旧会话（先建新的再关旧的，避免失败时丢状态；与 Load 语义一致）。
	nw := NewWindow()
	wcfg := gxapp.WindowConfig{
		Title:  blueprint.Title,
		Width:  cfg.Width,
		Height: cfg.Height,
		Backend: "skia",
	}
	// 固定时钟：注入后所有动画/transition 采样同一时刻，截图跨次一致。
	if n := cfg.Determinism.FixedClockUnixNano; n > 0 {
		fixed := time.Unix(0, n)
		nw.SetClock(func() time.Time { return fixed })
	}

	app, err := gxapp.OpenWith(wcfg, nw)
	if err != nil {
		return fmt.Errorf("skia offscreen OpenWith: %w", err)
	}
	if err := app.Render(blueprint.Build); err != nil {
		_ = app.Close()
		return fmt.Errorf("skia offscreen Render(%q): %w", blueprint.Name, err)
	}

	if p.w != nil || p.app != nil {
		p.closeSession()
	}
	p.w = nw
	p.app = app
	p.off = &offscreenApp{app: app, blueprint: blueprint, cfg: cfg}
	p.root = app.Instance().Root()
	p.width, p.height, p.loaded = cfg.Width, cfg.Height, true
	return nil
}

// syncRoot 在每次观测前把 root 指向当前 App 的实时场景树根。
// 真实 app 的 signal 更新可能触发 app.Render 重建树（新 Instance），故需刷新。
func (p *ProbeDriver) syncRoot() {
	if p.app != nil {
		if inst := p.app.Instance(); inst != nil {
			p.root = inst.Root()
		}
	}
}

// Trace 把最近一帧的 DrawLog/Hits 投影为结构化 RenderTrace。
// 首帧展开完整 Ops/Hits，其余帧只留计数，避免长会话体积爆炸。
func (p *ProbeDriver) Trace() (*probe.RenderTrace, error) {
	if !p.loaded {
		return nil, fmt.Errorf("skia probe 未 Load")
	}
	log := p.w.DrawLog()
	hits := p.w.Hits()
	ops := make([]probe.DrawOpTrace, 0, len(log))
	for _, op := range log {
		a := (op.ARGB >> 24) & 0xff
		r := (op.ARGB >> 16) & 0xff
		g := (op.ARGB >> 8) & 0xff
		b := op.ARGB & 0xff
		ops = append(ops, probe.DrawOpTrace{
			Kind: op.Kind, X: float64(op.X), Y: float64(op.Y),
			W: float64(op.W), H: float64(op.H),
			Color: fmt.Sprintf("#%02x%02x%02x alpha=%d", r, g, b, a),
			Text:  op.Name,
		})
	}
	ht := make([]probe.HitTrace, 0, len(hits))
	for _, h := range hits {
		id := ""
		if h.Node != nil {
			id = h.Node.ID.String()
		}
		ht = append(ht, probe.HitTrace{
			NodeID: id, X: float64(h.X), Y: float64(h.Y), W: float64(h.W), H: float64(h.H),
		})
	}
	frame := probe.FrameTrace{Index: p.w.Frames() - 1, OpCount: len(log), HitCount: len(hits), Ops: ops, Hits: ht}
	return &probe.RenderTrace{
		Backend: "skia",
		Mode:    probe.RenderModeCPURaster,
		Frames:  []probe.FrameTrace{frame},
	}, nil
}

// Resources 返回后端资源状态。
func (p *ProbeDriver) Resources() (*probe.ResourceStats, error) {
	if !p.loaded {
		return nil, fmt.Errorf("skia probe 未 Load")
	}
	p.w.mu.Lock()
	fonts := len(p.w.fonts)
	reuses := p.w.cache.reuses
	p.w.mu.Unlock()
	return &probe.ResourceStats{
		FramesDrawn: p.w.Frames(),
		FontsCached: fonts,
		CacheHits:   reuses,
	}, nil
}

// Resize 走真实 Window 的 Open（重新分配 raster canvas）路径，保持同一后端逻辑。
// 注意：真实 app 的布局基于新视口重算——通过重新 Draw 当前根实现。
// Reload 用真实建树函数再走一次 app.Render（全量重建：teardownTree + 新树 +
// needsFullSync）。用于复现桌面端"主题切换/Run/分隔条拖拽"那条全量重建路径下
// 组件状态（如浮层锚点 uid）是否仍自洽。与 signal 增量更新是两条不同路径。
func (p *ProbeDriver) Reload() error {
	if !p.loaded || p.off == nil || p.app == nil {
		return fmt.Errorf("skia probe 未 LoadApp")
	}
	if err := p.app.Render(p.off.blueprint.Build); err != nil {
		return err
	}
	p.syncRoot()
	return p.w.Draw(p.root)
}

func (p *ProbeDriver) Resize(width, height int) error {
	if !p.loaded {
		return fmt.Errorf("skia probe 未 Load")
	}
	if width <= 0 || height <= 0 {
		return fmt.Errorf("skia offscreen: 非法尺寸 %dx%d", width, height)
	}
	p.syncRoot()
	cfg := p.w.Config()
	cfg.Width, cfg.Height = width, height
	if err := p.w.Open(cfg); err != nil {
		return err
	}
	p.width, p.height = width, height
	return p.w.Draw(p.root)
}

// WaitIdle Skia 是同步光栅后端：drawNow 同步完成，signal 更新走
// InlineDispatcher 同步重绘，没有待处理的异步绘制任务。drain RAF 已在
// App.drawNow 帧首执行。此处仅做一次同步重绘确保最新状态落盘。
func (p *ProbeDriver) WaitIdle() error {
	if !p.loaded {
		return fmt.Errorf("skia probe 未 Load")
	}
	// 阶段 3：与 GPU 后端对齐——复用 core 的 probe.WaitIdle（Steady 收敛 + 多轮
	// drain + 超时诊断）。signal handler 写值后需连续 drain 响应式 effect 重建树，
	// 固定两轮变化量相同（含都为 0）才收敛，避免"changed==0 提前退出"读到旧树。
	seen := false
	var prevChanged int
	round := 0
	probeFn := func() probe.IdleState {
		round++
		changed := 0
		if p.app != nil {
			changed = p.app.Update() // drain 响应式更新，写回场景树
		}
		p.syncRoot()
		if err := p.w.Draw(p.root); err != nil {
			return probe.IdleState{Err: err}
		}
		pending := changed
		// warmup：合成事件写 signal 后 effect 可能异步排入；前 2 轮强制不稳定。
		warmup := round <= 2
		steady := seen && changed == prevChanged
		if warmup {
			pending, steady = 1, false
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
		return fmt.Errorf("Skia offscreen WaitIdle: %w", err)
	}
	return nil
}

// closeSession 关闭 gxapp 应用与 window（幂等）。
func (p *ProbeDriver) closeSession() {
	if p.app != nil {
		_ = p.app.Close()
		p.app = nil
	}
	if p.w != nil {
		_ = p.w.Close()
		p.w = nil
	}
	p.off = nil
	p.root = nil
	p.loaded = false
}

// 编译期断言：ProbeDriver 满足 probe.AppDriver。
var _ probe.AppDriver = (*ProbeDriver)(nil)

// ensure gxscene import used (root type): 保留显式引用以防未来重构丢失。
var _ *gxscene.Node
