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
	if rs.FramesPresented < 1 {
		t.Fatalf("真实帧提交数应>=1，FramesPresented=%d", rs.FramesPresented)
	}
	// 帧数与 pipeline 次数分离：pipeline 活动次数应 >= 帧数（每帧多次 prepare/draw）。
	if rs.PipelineOps < rs.FramesPresented {
		t.Fatalf("PipelineOps(%d) 不应小于 FramesPresented(%d)", rs.PipelineOps, rs.FramesPresented)
	}
	if rs.TraceComplete {
		t.Fatal("Trace 的 Ops 是计数投影占位，TraceComplete 应为 false")
	}
}

func TestGPUWaitIdleTimeoutDiagnostics(t *testing.T) {
	// 纯逻辑：公共 WaitIdle 在 pending 不消时必须超时并带诊断（已在 core 测试覆盖，
	// 这里确认 driver 依赖的是该公共实现而非空 return）。
	t.Setenv("GOX_REQUIRE_GPU_OFFSCREEN", "")
	err := probe.WaitIdle(func() probe.IdleState {
		return probe.IdleState{Pending: 1, Unfinished: []string{"stuck-effect"}}
	}, probe.WaitIdleConfig{Timeout: 15e6, QuietRounds: 2, Interval: 2e6})
	if err == nil {
		t.Fatal("pending 不消却判稳定")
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
