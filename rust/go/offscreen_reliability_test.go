package rustbackend

// offscreen_reliability_test.go：架构整改阶段 2 —— 验证 WaitIdle / Resize /
// 帧数分离在真实 GPU 离屏链路上确实工作（不是空实现/假数据）。

import (
	"testing"

	"github.com/robertpanvip/gox-core/runtime/probe"
)

func TestGPUWaitIdleRealSemantics(t *testing.T) {
	requireGPU(t)
	p := NewGPUProbeDriver()
	defer p.Close()
	cfg := probe.OffscreenConfig{Mode: probe.RenderModeGPUOffscreen, Width: 128, Height: 128,
		Determinism: probe.DeterminismConfig{DPR: 1, FixedClockUnixNano: 1700000000000000000}}
	if err := p.LoadApp(gpuSceneBlueprint(), cfg); err != nil {
		t.Fatalf("LoadApp: %v", err)
	}
	// WaitIdle 必须真的 drain 响应式更新到稳定（不再是 return nil 空操作）。
	// 判据：WaitIdle 内每轮 app.Update() 写入节点数收敛到 0。
	if err := p.WaitIdle(); err != nil {
		t.Fatalf("WaitIdle 失败: %v", err)
	}
	if changed := p.app.Update(); changed != 0 {
		t.Fatalf("WaitIdle 后仍有 %d 个节点待更新，未真正稳定", changed)
	}
	// 真实帧提交通过 GPU 离屏 Snapshot(Screenshot) 产生；WaitIdle 只负责收敛状态。
	snap, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, WithTree: true})
	if err != nil {
		t.Fatalf("Snapshot: %v", err)
	}
	if snap.Frames < 1 || snap.PNGSha256 == "" {
		t.Fatalf("应有真实 GPU 离屏帧与回读: frames=%d sha=%s", snap.Frames, snap.PNGSha256)
	}
	rs, err := p.Resources()
	if err != nil {
		t.Fatalf("Resources: %v", err)
	}
	if rs.FramesDrawn < 1 {
		t.Fatalf("真实帧提交数应>=1，FramesDrawn=%d", rs.FramesDrawn)
	}
}

// probe 包已移除公共 WaitIdle 工具，驱动改为内联收敛等待（带 maxRounds 超时保护）。
// 这里验证驱动 WaitIdle 在真实场景下能收敛且后续状态稳定。
func TestGPUWaitIdleConverges(t *testing.T) {
	requireGPU(t)
	p := NewGPUProbeDriver()
	defer p.Close()
	cfg := probe.OffscreenConfig{Mode: probe.RenderModeGPUOffscreen, Width: 64, Height: 64,
		Determinism: probe.DeterminismConfig{DPR: 1, FixedClockUnixNano: 1700000000000000000}}
	if err := p.LoadApp(gpuSceneBlueprint(), cfg); err != nil {
		t.Fatalf("LoadApp: %v", err)
	}
	if err := p.WaitIdle(); err != nil {
		t.Fatalf("WaitIdle 失败: %v", err)
	}
	if changed := p.app.Update(); changed != 0 {
		t.Fatalf("WaitIdle 后仍有 %d 个节点待更新，未真正稳定", changed)
	}
}

func TestGPUResizeRealWindowPath(t *testing.T) {
	requireGPU(t)
	p := NewGPUProbeDriver()
	defer p.Close()
	cfg := probe.OffscreenConfig{Mode: probe.RenderModeGPUOffscreen, Width: 128, Height: 128,
		Determinism: probe.DeterminismConfig{DPR: 1, FixedClockUnixNano: 1700000000000000000}}
	if err := p.LoadApp(gpuSceneBlueprint(), cfg); err != nil {
		t.Fatalf("LoadApp: %v", err)
	}
	if err := p.Resize(64, 48); err != nil {
		t.Fatalf("Resize 应走真实窗口路径: %v", err)
	}
	snap, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, WithTree: true})
	if err != nil {
		t.Fatalf("Resize 后 Snapshot: %v", err)
	}
	if int(snap.Viewport.W) != 64 || int(snap.Viewport.H) != 48 {
		t.Fatalf("Resize 后视口错误: %+v", snap.Viewport)
	}
}
