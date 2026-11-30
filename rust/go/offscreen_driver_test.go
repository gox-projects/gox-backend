package rustbackend

// offscreen_driver_test.go：验证 GPU Offscreen 走真实 wgpu 离屏渲染，
// 且能力声明明确区分 GPU/CPU，不相互冒充。

import (
	"path/filepath"
	"testing"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

func gpuSceneBlueprint() *probe.AppBlueprint {
	return &probe.AppBlueprint{
		Name: "gpu-fixture", Title: "GPU Fixture", Width: 128, Height: 128, Kind: "gx",
		Build: func() any {
			return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
				{Code: gxscene.OpElem, Arg: "div"},
				{Code: gxscene.OpAttr, Key: "width", Arg: "128"},
				{Code: gxscene.OpAttr, Key: "height", Arg: "128"},
				{Code: gxscene.OpAttr, Key: "bg", Arg: "#ff0000"},
				{Code: gxscene.OpClose},
			}})
		},
	}
}

func TestGPUOffscreenCapabilities(t *testing.T) {
	p := NewGPUProbeDriver()
	cap := p.Capabilities()
	if !cap.Offscreen || !cap.AppLoading || !cap.Readback {
		t.Fatalf("GPU 应声明 Offscreen/AppLoading/Readback: %+v", cap)
	}
	if len(cap.RenderModes) != 1 || cap.RenderModes[0] != probe.RenderModeGPUOffscreen {
		t.Fatalf("GPU 应只声明 gpu-offscreen，不冒充 CPU: %+v", cap.RenderModes)
	}
}

func TestGPUOffscreenRendersRealScene(t *testing.T) {
	if !offscreenAvailable() {
		t.Skip("本环境无 GPU adapter，GPU 离屏测试跳过（不回退 CPU）")
	}
	p := NewGPUProbeDriver()
	defer p.Close()
	cfg := probe.OffscreenConfig{Mode: probe.RenderModeGPUOffscreen, Width: 128, Height: 128,
		Determinism: probe.DeterminismConfig{DPR: 1, FixedClockUnixNano: 1700000000000000000}}
	if err := p.LoadApp(gpuSceneBlueprint(), cfg); err != nil {
		t.Fatalf("LoadApp: %v", err)
	}
	pngPath := filepath.Join(t.TempDir(), "gpu.png")
	snap, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: pngPath, WithTree: true})
	if err != nil {
		t.Fatalf("Snapshot(GPU): %v", err)
	}
	if snap.Mode != probe.RenderModeGPUOffscreen {
		t.Fatalf("模式应为 gpu-offscreen: %q", snap.Mode)
	}
	if snap.PNGSha256 == "" || len(snap.PNGSha256) != 64 {
		t.Fatalf("PNG/sha 缺失: %+v", snap)
	}
	if snap.Frames < 1 {
		t.Fatalf("未发生真实 GPU 绘制: frames=%d", snap.Frames)
	}
	if len(snap.Tree) == 0 {
		t.Fatal("节点树为空")
	}
	t.Logf("GPU 离屏渲染成功: frames=%d sha=%s", snap.Frames, snap.PNGSha256)
}

func TestGPUOffscreenRejectsTUIAndCPUMode(t *testing.T) {
	p := NewGPUProbeDriver()
	defer p.Close()
	if err := p.LoadApp(&probe.AppBlueprint{Name: "tui", Kind: "tui", UnsupportedReason: "无场景树",
		Build: func() any { return nil }}, probe.OffscreenConfig{}); err == nil {
		t.Error("TUI 应被拒绝")
	}
	if err := p.LoadApp(gpuSceneBlueprint(), probe.OffscreenConfig{Mode: probe.RenderModeCPURaster}); err == nil {
		t.Error("GPU 驱动应拒绝 cpu-raster 模式")
	}
}
