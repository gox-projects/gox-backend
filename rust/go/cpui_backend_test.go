//go:build gox_cpui

package rustbackend

// cpui_backend_test.go：CPUI 完整后端（app.Backend 注入形态）端到端验证。
// 真实窗口 + softbuffer 上屏，复用 Rust 后端全套窗口/事件/平台/诊断能力。

import (
	"os"
	"strings"
	"testing"
	"time"

	"github.com/robertpanvip/gox-core/platform"
	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestCPUIBackendContract(t *testing.T) {
	b := NewCPUIBackend()
	if b.Name() != "rust-cpui" {
		t.Fatalf("后端名: %q", b.Name())
	}
	desc, ok := b.(gxapp.BackendDescriptor)
	if !ok {
		t.Fatal("CPUIBackend 应实现 BackendDescriptor")
	}
	info := desc.Describe()
	if info.Protocol != "GRX3" || !strings.Contains(info.Renderer, "softbuffer") {
		t.Fatalf("描述异常: %+v", info)
	}
	caps, ok := b.(gxapp.BackendCapabilities)
	if !ok || !caps.Capabilities().Incremental {
		t.Fatal("CPUIBackend 应实现 BackendCapabilities 且声明 Incremental")
	}
	if _, ok := b.(gxapp.BackendInitializer); !ok {
		t.Fatal("CPUIBackend 应实现 BackendInitializer")
	}
	t.Logf("CPUI 后端契约: name=%s renderer=%s", info.Name, info.Renderer)
}

// 平台能力复用：CPUIBackend.InitBackend 直接复用 Backend.InitBackend 的
// RegisterPlatform，剪贴板/对话框/屏幕/快捷键/托盘/菜单/环境等能力全部注册。
func TestCPUIBackendPlatformCapabilities(t *testing.T) {
	b := CPUIBackend{}
	if err := b.InitBackend(); err != nil {
		t.Fatalf("InitBackend: %v", err)
	}
	info := platform.Env.Info()
	if info.OS == "" {
		t.Fatal("CPUI 后端初始化后 Env.Info().OS 应非空（平台能力已注册）")
	}
	t.Logf("CPUI 平台能力复用: OS=%s Arch=%s", info.OS, info.Arch)
}

func TestCPUIBackendNewWindowIsCPUMode(t *testing.T) {
	b := CPUIBackend{}
	w, err := b.NewWindow(gxapp.WindowConfig{Title: "cpui", Width: 64, Height: 64})
	if err != nil {
		t.Fatal(err)
	}
	cw, ok := w.(*Window)
	if !ok {
		t.Fatalf("NewWindow 应返回 *Window, got %T", w)
	}
	if !cw.cpuMode {
		t.Fatal("CPUIBackend.NewWindow 应置 cpuMode=true")
	}
}

// 真实窗口：装配 CPUI 后端 → Render → 泵多帧让 CPUI 光栅 + softbuffer 上屏发生。
// 需要 DISPLAY（Xvfb 或真实 X）。无 DISPLAY 时跳过，不当作失败。
func TestCPUIBackendRealWindow(t *testing.T) {
	if !hasDisplay() {
		t.Skip("无 DISPLAY，跳过真实窗口测试")
	}
	h := gxapp.Use(NewCPUIBackend())
	defer h.Close()

	appInst, err := h.Render(func() any {
		return scene.Render(scene.Template{Ops: []scene.Op{
			{Code: scene.OpElem, Arg: "div"},
			{Code: scene.OpAttr, Key: "width", Arg: "120"},
			{Code: scene.OpAttr, Key: "height", Arg: "80"},
			{Code: scene.OpAttr, Key: "bg", Arg: "#2563eb"},
			{Code: scene.OpChildText, Arg: "CPUI window"},
			{Code: scene.OpClose},
		}})
	}, gxapp.WindowConfig{Title: "CPUI Backend E2E", Width: 120, Height: 80})
	if err != nil {
		t.Fatalf("Render: %v", err)
	}
	if appInst == nil {
		t.Fatal("Render 返回 nil App")
	}

	win := h.WindowOf(appInst)
	cw, ok := win.(*Window)
	if !ok || !cw.cpuMode {
		t.Fatalf("窗口应为 CPUI 模式: %T cpuMode=%v", win, ok && cw.cpuMode)
	}

	// 泵若干帧：首帧 RedrawRequested 触发 CPUI 渲染 + softbuffer 上屏。
	for i := 0; i < 8; i++ {
		if err := cw.Poll(); err != nil {
			t.Fatalf("Poll #%d: %v", i, err)
		}
		time.Sleep(30 * time.Millisecond)
	}
	if err := appInst.DrawNow(); err != nil {
		t.Fatalf("DrawNow: %v", err)
	}
	for i := 0; i < 4; i++ {
		if err := cw.Poll(); err != nil {
			t.Fatalf("Poll2 #%d: %v", i, err)
		}
		time.Sleep(30 * time.Millisecond)
	}

	// 诊断探针复用：CPU 模式返回同一个 *Window，inspector/boxes/perf/mem/node_props
	// 全部走窗口 handle 的 C ABI，与渲染后端无关。逐一调用确保 CPU 窗口下不崩溃。
	boxes := cw.DebugAllBoxes()
	t.Logf("CPUI 诊断 DebugAllBoxes: %d 个盒子", len(boxes))
	cw.SetInspector("1")
	cw.ClearInspector()
	cw.SetNodeProp("1", "probe", "cpui")
	prop := cw.NodeProps("1")
	t.Logf("CPUI 诊断 NodeProps: %s", prop)
	cw.ClearNodeProp("1", "probe")
	cw.ClearAllNodeProps()
	_ = cw.DebugPerf(2)
	_ = cw.DebugMem(2)

	t.Log("CPUI 真实窗口：Render + 多帧 Poll + CPUI 光栅 + softbuffer 上屏完成，无崩溃；诊断探针复用有效")
}

func hasDisplay() bool {
	return strings.TrimSpace(os.Getenv("DISPLAY")) != ""
}
