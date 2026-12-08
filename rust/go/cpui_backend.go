//go:build gox_cpui

package rustbackend

// cpui_backend.go：CPUI 完整后端（app.Backend 注入形态）。
//
// 与 Backend（wgpu）并列的应用后端：可 app.Use(rustbackend.NewCPUIBackend()) 注入，
// 驱动真实窗口应用。窗口/事件循环/输入命中/平台能力/诊断探针全部复用 Rust 后端
// 那套 C ABI；唯一差别是窗口末端渲染走 CPUI 光栅 + softbuffer 上屏（无 wgpu surface）。
//
// 装配：
//
//	app := app.Use(rustbackend.NewCPUIBackend())
//	app.Render(build, app.WindowConfig{Title: "CPUI", Width: 800, Height: 600})
//	app.Run()
//
// 这补齐了此前 CPUI 只有离屏 probe driver（cpui_driver.go）而缺的"完整运行时后端"面。

import (
	"runtime"

	app "github.com/robertpanvip/gox-core/runtime/app"
)

// CPUIBackend 实现 app.Backend：CPUI 纯 CPU 渲染 + softbuffer 上屏的完整后端。
type CPUIBackend struct{}

var _ app.Backend                = CPUIBackend{}
var _ app.BackendInitializer     = CPUIBackend{}
var _ app.BackendDescriptor      = CPUIBackend{}
var _ app.BackendCapabilities    = CPUIBackend{}

func (CPUIBackend) Name() string { return "rust-cpui" }

// InitBackend / ShutdownBackend 复用 Rust 后端的进程级平台能力注册
// （剪贴板/对话框/托盘/菜单/快捷键/屏幕）。CPUI 与 wgpu 后端共享这些能力。
func (CPUIBackend) InitBackend() error   { return Backend{}.InitBackend() }
func (CPUIBackend) ShutdownBackend()     { Backend{}.ShutdownBackend() }

func (CPUIBackend) Describe() app.BackendInfo {
	return app.BackendInfo{
		Name:     "rust-cpui",
		Version:  Version(),
		Protocol: "GRX3",
		Renderer: "cpui-render (HarfRust/Skrifa) + softbuffer (CPU, no wgpu surface)",
	}
}

// Capabilities：与 Rust 后端一致，但不声明 VSyncControl（softbuffer 无 present 模式）。
func (CPUIBackend) Capabilities() app.Capabilities {
	windowPassthrough := runtime.GOOS == "linux" || runtime.GOOS == "windows" || runtime.GOOS == "darwin"
	regionPassthrough := runtime.GOOS == "linux"
	return app.Capabilities{
		Incremental:       true,
		Transparent:       true,
		MousePassthrough:  windowPassthrough || regionPassthrough,
		WindowPassthrough: windowPassthrough,
		RegionPassthrough: regionPassthrough,
	}
}

// NewWindow 创建 CPUI 窗口：复用 Window 全套能力，仅置 cpuMode 让 Open 走
// gx_window_new_cpui（CPUI 光栅 + softbuffer 上屏）。
func (CPUIBackend) NewWindow(cfg app.WindowConfig) (app.Window, error) {
	w := NewWindow()
	if w == nil {
		return nil, errBackendWindowNil
	}
	w.cpuMode = true
	return w, nil
}

// NewCPUIBackend 返回 CPUI 后端接入接口值（app.Use 的注入点）。
func NewCPUIBackend() app.Backend { return CPUIBackend{} }
