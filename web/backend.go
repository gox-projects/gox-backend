package web

import (
	app "github.com/robertpanvip/gox-core/runtime/app"
)

// Backend 实现 app.Backend 接口：接入层按接口形状注入，核心零依赖本包。
//
// 装配形态（对应 GX 的 gx.use(Backend)，与桌面后端同一接入路径）：
//
//	app := app.Use(web.NewBackend())
//	app.Render(func() any { return ui.App() },
//	    app.WindowConfig{Title: "WASM Demo", Width: 1200, Height: 800})
//	app.Run()
//
// Web 端特殊性：窗口挂在 DOM 容器上，selector 由 NewWindow 的 cfg 之外的
// 途径指定——本实现的约定是 WindowConfig.X/Y 之外的扩展字段不适用，selector
// 由 Backend 构造函数携带（NewBackendWithSelector），默认 "#app"。
type webBackend struct {
	selector string
}

// 确保满足接入接口（app.Backend）。
var _ app.Backend = webBackend{}

// Name 返回后端标识（故障归因 Fault.Backend / 调试输出用）。
func (b webBackend) Name() string { return "web" }

// NewWindow 为一扇窗口创建独立 Window 实例（挂到 Backend 携带的 DOM selector）。
func (b webBackend) NewWindow(cfg app.WindowConfig) (app.Window, error) {
	return Open(b.selector)
}

// NewBackend 返回 web 的接入接口值（gx.use(Backend) 的注入点），默认挂 "#app"。
func NewBackend() app.Backend { return webBackend{selector: "#app"} }

// NewBackendWithSelector 返回挂指定 DOM 容器的接入接口值（多窗各自容器）。
func NewBackendWithSelector(selector string) app.Backend {
	return webBackend{selector: selector}
}

// Describe 实现可选描述接口（app.BackendDescriptor）。
func (b webBackend) Describe() app.BackendInfo {
	return app.BackendInfo{
		Name:     "web",
		Version:  "gxbackend-web 0.1.0",
		Protocol: "DOM mirror incremental",
		Renderer: "browser DOM",
	}
}

// Capabilities 实现可选能力声明（app.BackendCapabilities）。
func (b webBackend) Capabilities() app.Capabilities {
	return app.Capabilities{
		MultiWindow: true, // 无平台窗口管理器约束，每窗挂各自 DOM 容器
	}
}
