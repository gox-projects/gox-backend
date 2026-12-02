//go:build !js || !wasm

package gxweb

// offscreen_driver.go：Web 后端对 probe.AppDriver 的实现（架构整改阶段 6）。
//
// 设计要点（严格遵守诚实原则）：
//  1. LoadApp 走 gxapp.OpenWith(cfg, webWindow) + app.Render(blueprint.Build)——
//     组件生命周期、signal/effect、首帧绘制全程走正常链路，不绕过、不 mock；
//     与 Skia/Rust/GPUI 的 AppDriver 语义一致，真实应用可跨后端跑同一脚本。
//  2. Web 的"渲染"是 DOM 镜像（memDriver），不是光栅像素：用独立 RenderModeDOMMirror
//     声明，绝不冒充 cpu-raster（无像素 readback）或 gpu-offscreen（无 GPU）。
//  3. Trace 投影 DOM 镜像的真实节点数为结构化记录，并用 OpsPlaceholder=true 明确：
//     这是镜像计数投影，不是逐条绘制指令。
//  4. Resources 报告真实帧数（w.Frames()）与 DOM 节点数，无纹理/GPU 计数如实为 0。
//  5. WaitIdle 复用 core probe.WaitIdle，判据用 app.Update() 写入节点数（同 GPU 后端），
//     避免用帧号导致永不收敛；warmup 轮防 effect 异步排入前误判稳定。
//
// 依赖方向：web → gxcore(app/probe/scene)，核心不反向依赖本包。

import (
	"fmt"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

// LoadApp 用真实 GX 应用的建树函数装载并走完整生命周期。
func (p *ProbeDriver) LoadApp(blueprint *probe.AppBlueprint, cfg probe.OffscreenConfig) error {
	if blueprint == nil || blueprint.Build == nil {
		return fmt.Errorf("web offscreen: blueprint/Build 为空")
	}
	cfg = cfg.Normalize()
	if cfg.Mode != probe.RenderModeDOMMirror {
		return fmt.Errorf("web offscreen: 本后端仅支持 dom-mirror，收到 %q（Web 无光栅像素，不冒充 cpu-raster/gpu）", cfg.Mode)
	}
	if blueprint.Kind == "tui" || blueprint.UnsupportedReason != "" {
		return fmt.Errorf("web offscreen: 应用 %q 不支持: %s", blueprint.Name, blueprint.UnsupportedReason)
	}

	// 用 memDriver 构造 Web Window，注入 gxapp 生命周期。
	d := newMemDriver()
	w := NewWithDriver(d)
	wcfg := gxapp.WindowConfig{
		Title: blueprint.Title, Width: cfg.Width, Height: cfg.Height, Backend: "web",
	}
	app, err := gxapp.OpenWith(wcfg, w)
	if err != nil {
		return fmt.Errorf("web offscreen OpenWith: %w", err)
	}
	// native memDriver 走 InlineDispatcher 同步重绘（无 FrameClock，那是 wasm 路径）。
	if err := app.Render(blueprint.Build); err != nil {
		_ = app.Close()
		return fmt.Errorf("web offscreen Render(%q): %w", blueprint.Name, err)
	}

	if p.app != nil {
		_ = p.app.Close()
	}
	p.w, p.d, p.app = w, d, app
	p.blueprint, p.cfg = blueprint, cfg
	p.root = app.Instance().Root()
	p.width, p.height, p.loaded = cfg.Width, cfg.Height, true
	return nil
}

// syncRoot 每次观测前把 root 指向 App 的实时场景树根（signal 可能重建 Instance）。
func (p *ProbeDriver) syncRoot() {
	if p.app != nil {
		if inst := p.app.Instance(); inst != nil {
			p.root = inst.Root()
		}
	}
}

// Trace 把 DOM 镜像的节点数投影为结构化 RenderTrace。
// OpsPlaceholder=true 明确：这是镜像计数投影，不是逐条绘制指令。
func (p *ProbeDriver) Trace() (*probe.RenderTrace, error) {
	if !p.loaded {
		return nil, fmt.Errorf("web probe 未 Load")
	}
	p.syncRoot()
	nodeCount := len(p.w.nodes)
	ops := make([]probe.DrawOpTrace, 0, nodeCount)
	for id, m := range p.w.nodes {
		ops = append(ops, probe.DrawOpTrace{Kind: "dom-node", Text: m.kind, NodeID: id.String()})
	}
	frame := probe.FrameTrace{
		Index: int(p.w.Frames()) - 1, OpCount: nodeCount,
		Ops: ops, OpsPlaceholder: true,
	}
	return &probe.RenderTrace{
		Backend: "web", Mode: probe.RenderModeDOMMirror,
		Frames: []probe.FrameTrace{frame},
	}, nil
}

// Resources 报告 Web 真实可观测资源：帧数（Present 次数）与 DOM 镜像节点数。
// 无纹理/GPU 计数如实为 0，不虚构；TraceComplete=false（计数投影）。
func (p *ProbeDriver) Resources() (*probe.ResourceStats, error) {
	if !p.loaded {
		return nil, fmt.Errorf("web probe 未 Load")
	}
	frames := int(p.w.Frames())
	return &probe.ResourceStats{
		FramesDrawn:     frames,
		FramesPresented: frames,
		CacheHits:       len(p.w.nodes), // DOM 镜像节点数（真实），借 CacheHits 字段表达
		TraceComplete:   false,
	}, nil
}

// Reload 用真实建树函数再走一次 app.Render（全量重建），复现全量重建路径。
func (p *ProbeDriver) Reload() error {
	if p.app == nil || p.blueprint == nil {
		return fmt.Errorf("web probe 未 LoadApp")
	}
	if err := p.app.Render(p.blueprint.Build); err != nil {
		return err
	}
	p.syncRoot()
	return nil
}

// Resize 走真实 Window.Open（重配视口 + 重挂全局事件），再重新 Present 当前根。
func (p *ProbeDriver) Resize(width, height int) error {
	if !p.loaded {
		return fmt.Errorf("web probe 未 Load")
	}
	if width <= 0 || height <= 0 {
		return fmt.Errorf("web offscreen: 非法尺寸 %dx%d", width, height)
	}
	p.syncRoot()
	cfg := p.w.Config()
	cfg.Width, cfg.Height = width, height
	if err := p.w.Open(cfg); err != nil {
		return err
	}
	p.width, p.height = width, height
	// 触发窗口级 onResize 全局事件（响应节点 handler 收到新尺寸）。
	p.w.FireGlobalEvent("onResize", FiredEvent{Width: float64(width), Height: float64(height)})
	if p.app != nil {
		return p.app.DrawNow()
	}
	return p.w.Draw(p.root)
}

// WaitIdle 复用 core probe.WaitIdle；判据用 app.Update() 写入节点数（同 GPU 后端）。
func (p *ProbeDriver) WaitIdle() error {
	if !p.loaded || p.app == nil {
		return fmt.Errorf("web probe 未 LoadApp")
	}
	seen := false
	var prevChanged int
	round := 0
	probeFn := func() probe.IdleState {
		round++
		changed := p.app.Update() // drain 响应式更新（重算 getter，写回场景树）
		if err := p.app.DrawNow(); err != nil {
			return probe.IdleState{Err: err}
		}
		if lastErr := p.app.LastDrawError(); lastErr != nil {
			return probe.IdleState{Err: lastErr}
		}
		p.syncRoot()
		pending := changed
		warmup := round <= 2 // 防 effect 异步排入前误判稳定
		steady := seen && changed == prevChanged
		if warmup {
			pending = 1
			steady = false
		}
		prevChanged = changed
		seen = true
		return probe.IdleState{
			Version: uint64(changed),
			Pending: pending,
			Steady:  steady,
		}
	}
	if err := probe.WaitIdle(probeFn, probe.WaitIdleConfig{}); err != nil {
		return fmt.Errorf("web offscreen WaitIdle: %w", err)
	}
	return nil
}

// Close 释放真实 app 会话（若有）与声明式会话。
func (p *ProbeDriver) Close() error {
	if p.app != nil {
		err := p.app.Close()
		p.app = nil
		p.loaded = false
		return err
	}
	p.loaded = false
	return nil
}
