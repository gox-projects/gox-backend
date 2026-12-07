package rustbackend

import (
	"errors"
	"runtime"
	"sync"

	app "github.com/robertpanvip/gox-core/runtime/app"
)

// Backend 实现 app.Backend 接口：接入层按接口形状注入，核心零依赖本包。
//
// 装配形态（对应 GX 的 gx.use(Backend)）：
//
//	app := app.Use(rustbackend.NewBackend())
//	app.Render(func() any { return ui.App() },
//	    app.WindowConfig{Title: "Main Window", Width: 1200, Height: 800})
//	app.Render(func() any { return ui.Settings() },
//	    app.WindowConfig{Title: "Settings", Width: 600, Height: 400})
//	app.Run() // 全部窗口退出才返回
//
// 每扇窗口调用一次 NewWindow，得到独立 Window 实例（独立事件泵 / 渲染上下文）。
// Window 实现的 UIExecutor / WindowBinder 扩展接口由 Host 在装配时按能力探测注入，
// 本类型无需转发。
// errBackendWindowNil：NewWindow 不会被拒的情况，防御性兜底。
var errBackendWindowNil = errors.New("rustbackend: 创建窗口失败")

type Backend struct{}

// 确保满足接入接口（app.Backend）。
var _ app.Backend = Backend{}

// Name 返回后端标识（故障归因 Fault.Backend / 调试输出用）。
func (Backend) Name() string { return "rust" }

// ---- 可选能力段（app.BackendInitializer / BackendDescriptor /
// BackendCapabilities，Host 装配时探测注入）----

// Init 生命周期状态（评审 P1）：进程级幂等 + 失败可重试。
//
// 旧实现用 sync.Once + 局部 err：首次探测失败后 Once 被消耗，后续调用恒返回 nil，
// 掩盖初始化失败。改为带锁状态机——只在成功后标记 done；失败保留 err 且不置 done，
// 允许下一次调用重试。RegisterPlatform 自身幂等可重入（见 platform.go）。
var (
	initMu   sync.Mutex
	initDone bool
	initErr  error
)

// InitBackend 实现可选生命周期钩子：预探测 C ABI（静态库缺失 / 符号不符
// 在首个窗口创建前尽早报错）。字体库等进程级资源由渲染端惰性加载。
func (Backend) InitBackend() error {
	initMu.Lock()
	defer initMu.Unlock()
	if initDone {
		return initErr
	}
	if Version() == "" {
		initErr = errors.New("rustbackend: C ABI 探测失败（静态库缺失或符号不符）")
		return initErr
	}
	// 注册桌面平台能力到 gox-core/platform（剪贴板/对话框/通知/窗口控制等）。
	RegisterPlatform()
	initDone = true
	initErr = nil
	return nil
}

// ShutdownBackend 实现可选生命周期钩子：清理平台级回调（快捷键/托盘），
// 并重置 Init 状态，使同一进程内重建 Host 时能重新 Init + RegisterPlatform。
func (Backend) ShutdownBackend() {
	ShutdownPlatform()
	initMu.Lock()
	initDone = false
	initErr = nil
	initMu.Unlock()
}

// Describe 实现可选描述接口：版本串来自 C ABI gx_window_version，
// 协议标识与渲染器为静态声明（与构建 feature 对应）。
func (Backend) Describe() app.BackendInfo {
	return app.BackendInfo{
		Name:     "rust",
		Version:  Version(),
		Protocol: "GRX3",
		Renderer: "wgpu+glyphon (tiny-skia CPU fallback)",
	}
}

// Capabilities 实现可选能力声明。MultiWindow 保持未声明（零值 false）：
// 当前每窗独立 winit EventLoop；gox-core 的 Host 已按此声明强制拒绝第二扇窗
// （审查 P1），使平台限制从"仅供查询"变成实际约束。macOS 的 EventLoop 主线程
// 亲和仍需完整主线程生命周期设计（仅 LockOSThread 不够——EventLoop 在 Render
// 阶段已创建），这是刻意保留的已知限制，不以虚假的线程固定换取错误安全感。
// Incremental=true：GRX3 全量帧 + delta 动作流；Transparent=true：winit
// with_transparent；VSyncControl=true：gx_window_set_vsync 运行时切换
// Fifo/Mailbox/Immediate。
//
// 鼠标穿透（评审 P2 精确能力模型）：整窗级在 Linux/X11、Windows、macOS 支持，
// Wayland 不支持；区域级（XShape）仅 Linux/X11 支持。旧的单一 MousePassthrough
// 位无法表达平台差异，现按 WindowPassthrough/RegionPassthrough 精确上报，
// MousePassthrough 兼容位 = 两者之或。
func (Backend) Capabilities() app.Capabilities {
	windowPassthrough := runtime.GOOS == "linux" || runtime.GOOS == "windows" || runtime.GOOS == "darwin"
	regionPassthrough := runtime.GOOS == "linux" // XShape 命中形状仅 Linux/X11 接线
	return app.Capabilities{
		Incremental:       true,
		Transparent:       true,
		MousePassthrough:  windowPassthrough || regionPassthrough,
		WindowPassthrough: windowPassthrough,
		RegionPassthrough: regionPassthrough,
	}
}

// NewWindow 为一扇窗口创建独立 Window 实例。窗口配置在 Open 阶段（Host 装配）传入。
func (Backend) NewWindow(cfg app.WindowConfig) (app.Window, error) {
	w := NewWindow()
	if w == nil {
		return nil, errBackendWindowNil
	}
	return w, nil
}

// NewBackend 返回 rustbackend 的接入接口值（gx.use(Backend) 的注入点）。
func NewBackend() app.Backend { return Backend{} }
