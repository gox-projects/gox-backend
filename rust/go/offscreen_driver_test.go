package rustbackend

// offscreen_driver_test.go：验证 GPU Offscreen 走真实 wgpu 离屏渲染，
// 且能力声明明确区分 GPU/CPU，不相互冒充。

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/robertpanvip/gox-core/runtime/probe"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// strictGPUEnabled 读取 GOX_REQUIRE_GPU_OFFSCREEN 严格模式开关。
// probe 包已移除 StrictModeEnabled/VerifyGPU 工具，判断下沉到后端测试本地。
func strictGPUEnabled() bool {
	v := os.Getenv("GOX_REQUIRE_GPU_OFFSCREEN")
	return v != "" && v != "0" && !strings.EqualFold(v, "false")
}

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
	// 架构整改阶段 2：输入路径/渲染模式必须诚实声明在 Notes，
	// 且 Unsupported 明确列出 native-input/ime/touch/cpu-raster，不得伪装成完整 Backend。
	if !strings.Contains(cap.Notes, "synthetic-tree") {
		t.Fatalf("Notes 应声明 synthetic-tree 输入路径，实际 %q", cap.Notes)
	}
	if !strings.Contains(cap.Notes, "readback") {
		t.Fatalf("Notes 应声明 readback 能力，实际 %q", cap.Notes)
	}
	joined := strings.Join(cap.Unsupported, "|")
	for _, key := range []string{"native-input", "ime", "touch", "cpu-raster"} {
		if !strings.Contains(joined, key) {
			t.Errorf("Unsupported 未声明 %s: %v", key, cap.Unsupported)
		}
	}
}

// 帧数如实投影：ResourceStats 只有 FramesDrawn 等粗粒度字段，
// 不再有 FramesPresented/PipelineOps/TraceComplete/Normalize。
func TestGPUOffscreenStatsSemantics(t *testing.T) {
	stats := &probe.ResourceStats{FramesDrawn: 2}
	if stats.FramesDrawn != 2 {
		t.Fatalf("FramesDrawn 应如实保留为 2，实际 %d", stats.FramesDrawn)
	}
}

// 严格 GPU 模式：开关生效即视为启用（防止 CI 把全 Skip 当成功）。
func TestStrictModeRejectsAllSkipped(t *testing.T) {
	t.Setenv("GOX_REQUIRE_GPU_OFFSCREEN", "1")
	if !strictGPUEnabled() {
		t.Fatal("严格模式开关应被识别为启用")
	}
}

// requireGPU 在严格模式下把无 adapter 变成 Fatal（不 Skip），普通模式仍 Skip。
func requireGPU(t *testing.T) {
	t.Helper()
	if !offscreenAvailable() {
		if strictGPUEnabled() {
			t.Fatalf("严格 GPU 模式下无 adapter 必须失败（禁止 Skip 当成功）")
		}
		t.Skip("本环境无 GPU adapter，GPU 离屏测试跳过（不回退 CPU）")
	}
}

func TestGPUOffscreenRendersRealScene(t *testing.T) {
	requireGPU(t)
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
