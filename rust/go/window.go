// Package rustbackend 是 GX 的 Rust 渲染后端适配层（cgo 消费 Rust 静态库）。
//
// 依赖方向：本包 → GX host（runtime/app, runtime/scene）；host 零改动。
//
// 数据流：
//
//	GX 响应式 → Host 提交 Frame{Root,Changes,Version} → Window.Present 序列化成二进制协议 → CABI → Rust 渲染
//	Rust 命中/IME → 事件回调 → goEventBridge → Window.events → Dispatcher → node.DispatchBubble
//
// 增量由 Host 经 Frame 契约主动交付（见 app.FramePresenter），后端零反向依赖。
package rustbackend

import (
	"encoding/json"
	"fmt"
	"os"
	"strings"
	"sync"
	"sync/atomic"
	"time"
	"unsafe"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/scheduler"
)

// Window 实现 app.Window + app.FramePresenter，把绘制委托给 Rust 静态库。
//
// 传输采用增量动作流（Zed 式）：首帧发全量快照（Rust 建镜像树），
// 之后每帧只发 Frame.Changes 里的增量动作；遇结构动作退化重发快照。
//
// 增量由 Host 通过 Frame 契约随帧交付（Present），后端不再反向持有 App 取
// Changes——这正是 Host 架构评审 P0「增量提交通道」要求的接入方式。
// cpuWindowNew 是 CPUI 建窗钩子（与 cWindowNewEx 同签名）。
// 主构建为 nil（永远走 wgpu）；带 build tag gox_cpui 的 cpui_backend.go 在包
// 初始化时注入 CPUI 实现。这样主构建的 cgo prolog 不引用 gx_window_new_cpui，
// 链接无 cpui feature 的静态库时不会 undefined reference（远端 CI 修复的约束）。
var cpuWindowNew func(width, height int, title string, decorated int, transparent, alwaysOnTop bool, opacity float32, visible bool) unsafe.Pointer

type Window struct {
	dumpSeq int
	handle  unsafe.Pointer
	cfg     app.WindowConfig
	// cpuMode=true 时窗口末端走 CPUI 光栅 + softbuffer 上屏（无 wgpu surface），
	// 其余窗口/事件/输入/平台/诊断能力完全复用。由 CPUIBackend.NewWindow 置位。
	cpuMode bool

	hasBase     bool   // Rust 侧是否已成功建立基线镜像树
	lastVersion uint64 // 最近一次成功 Present 的 Frame.Version（丢帧检测）
	grx3        bool   // 后端支持 GRX3（协议 minor>=3）：NodeID u64 直传编码
	events      chan inputEvent
	dispatcher  func(ev InputEvent)
	mu          sync.Mutex
	closed      bool

	// leaseMu 是 C ABI 句柄租约（P0 UAF 修复）：所有调用 Rust handle 的 cgo 操作
	// 必须先 RLock，Close 先 Lock 再 destroy。这样 Close 会等待所有在途 cgo
	// 调用完成后才释放 Backend，杜绝 Poll/Draw/平台操作与 Destroy 并发导致的
	// use-after-free。sync.RWMutex 零值可用——直接构造的测试 Window 也安全。
	// 锁顺序恒定：leaseMu → mu（任何持 mu 的代码不得反向获取 leaseMu）。
	leaseMu sync.RWMutex

	// 事件分级（评审 P1）：events 是可靠交付通道；overflow 是可靠事件在
	// events 满时的无界溢出缓冲（不丢），mergeSlot 只保留最新可合并事件。
	// pump 回调线程写入 overflow/mergeSlot 后，Poll 每轮搬运消费。
	overflow  []inputEvent
	mergeSlot *inputEvent
	pump      chan struct{}

	// 生命周期（P4 目标态）：窗口由 Host 主循环 Poll 驱动，无自驱 Run。
	// pumped 记录是否泵过（Close 决定是否需要让 Rust 事件循环退出）；
	// closeRequested 在 pump 返回 Exit（用户点关闭 / 请求关闭）后置位。
	pumped         bool
	closeRequested bool
	destroyed      bool
	regKey         uintptr // 全局注册表 key，Close 时注销（评审 P1 泄漏）

	// 统一帧时钟（BACKEND_ARCHITECTURE_V2 阶段 1）：Signal 更新合并成一帧，
	// Host 主循环每轮 Poll 派发绘制（App.SetFrameClock 时启用）。wakeHook 是
	// Host 注入的空闲打断函数（app.IdleWaker）：RequestFrame 即时唤醒主循环。
	frameClock *scheduler.LoopClock
	wakeHook   func()

	// eventHook 是 inspector 调试用的事件观察钩子（SetEventHook 注入）。
	// 默认 nil——普通发布路径零开销。仅在 GX_INSPECT 调试桥启动时赋值，
	// 由 postEvent 非阻塞调用，把 click/pointer/key 等事件送进 Console。
	eventHook func(kind, nodeID, event string, x, y float32)

	// UIExecutor（宿主提案 §6.1）：Post 把绘制回调/微任务投递到 Run 事件泵
	// goroutine 执行——Run 的 select 循环就是桌面端「UI 线程」。Run 未启动时
	// 任务按 FIFO 排队等待（与 skia 装配层 loop.Queue 语义一致）；Close 后拒绝。
	// postCh 容量 1 只做唤醒信号（postQ 本身无界，不丢任务）。
	postQ  []func()
	postCh chan struct{}

	// drawFn 仅供测试注入：模拟 cWindowDraw 的返回码与捕获发送字节。
	// 生产环境为 nil，走真实 cgo 调用 cWindowDraw。
	drawFn func(data []byte) int

	// closeBackendFn 仅供测试注入：替代 Close 里的 close/poll/destroy cgo 序列，
	// 让并发测试能观测 destroy 时机而无需真实 Rust 句柄。生产 nil。
	closeBackendFn func(handle unsafe.Pointer, pumped bool)
}

// leaseHandle 在租约保护下读取 handle。成功时调用方【必须】配对 releaseLease()，
// 且整个 cgo 调用必须发生在这对调用之间。它保证：
//   - 读取 handle 期间持有读锁，Close 的写锁会等待本操作完成才 destroy；
//   - closed / nil 在租约内判定，避免取出后到调用前的状态翻转（TOCTOU）。
//
// 返回的 ok=false 表示窗口已关闭或未打开，调用方应安全地 no-op / 返回错误。
//
//	func (w *Window) X() {
//	    h, ok := w.leaseHandle()
//	    if !ok { return }
//	    defer w.releaseLease()
//	    cXxx(h, ...)
//	}
func (w *Window) leaseHandle() (unsafe.Pointer, bool) {
	w.leaseMu.RLock()
	if w.closed || w.handle == nil {
		w.leaseMu.RUnlock()
		return nil, false
	}
	return w.handle, true // 调用方负责 releaseLease()
}

func (w *Window) releaseLease() { w.leaseMu.RUnlock() }

// isClosed 在 mu 保护下读 closed（租约外判定用）。
func (w *Window) isClosed() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.closed
}

// leaseOpened 在租约内取句柄，并确认窗口已泵过帧（Rust 渲染端已就绪）。
// 供 Inspector / Debug / 平台查询类方法使用，调用方必须配对 releaseLease()。
// 锁序：leaseMu(读) → mu，与 Open/Close 的写锁顺序一致。
func (w *Window) leaseOpened() (unsafe.Pointer, bool) {
	handle, ok := w.leaseHandle()
	if !ok {
		return nil, false
	}
	w.mu.Lock()
	pumped := w.pumped
	w.mu.Unlock()
	if !pumped {
		w.releaseLease()
		return nil, false
	}
	return handle, true
}

// reliable 报告事件是否必须可靠、有序交付（评审 P1 事件分级）。
// IME 提交/预编辑、键盘、指针按下/抬起、滚轮、点击、焦点属于可靠事件，
// 不能静默丢弃（丢失一次滚轮/按下都会让翻译层状态机错乱）；
// pointer_move 是高频状态事件，可合并只保留最新——拖拽/选区扩展只需
// 最新位置，丢中间值无语义影响。
func (e inputEvent) reliable() bool {
	switch e.Kind {
	case "click", "focus", "ime_enabled", "ime_disabled", "ime_commit", "ime_preedit", "backspace",
		// key_command（阶段 4 的 Escape/Delete/Ctrl+快捷键归一命令）是可靠的一次性语义事件，
		// 必须先于 ime 写入：若被当高频事件走 mergeSlot，快速连按会互相覆盖导致丢命令。
		"key_command", "keydown", "keyup", "key", "pointer_down", "pointer_up", "wheel",
		// dragstart/drop/dragend 是一次性语义事件，绝不能在 dragover 高频流下被
		// 合并槽覆盖（否则 drop 丢失、目标卡在拖拽态）。drag 事件统一按可靠处理。
		"drag",
		// 动画/过渡起止是一次性语义事件：Start 与 End 必须各自送达，若在高频
		// pointer_move 流下被合并槽覆盖会丢失 End，导致 handler 永久停在"进行中"。
		"animation", "transition":
		return true
	default:
		return false // pointer_move 及未来新增的高频状态事件 → 合并槽
	}
}

// postEvent 是 Rust 回调（goEventBridge）与 Focus 之外的统一事件投递口。
// 可靠事件绝不丢弃（chan 满则进无界 overflow）；可合并事件覆盖 mergeSlot。
func (w *Window) postEvent(ev inputEvent) {
	// inspector 事件观察钩子：默认 nil 零开销；仅在调试桥启动时注入。
	// 直接读取（字段在 Start 前写入、Close 后清空，与事件泵主线程无竞态窗口）。
	if hook := w.eventHook; hook != nil {
		hook(ev.Kind, ev.NodeID, ev.Event, ev.X, ev.Y)
	}
	if ev.reliable() {
		select {
		case w.events <- ev:
		default:
			w.mu.Lock()
			w.overflow = append(w.overflow, ev)
			w.mu.Unlock()
		}
	} else {
		w.mu.Lock()
		cp := ev
		w.mergeSlot = &cp
		w.mu.Unlock()
	}
	// 非阻塞唤醒 Run 去 drain 溢出/合并槽。
	select {
	case w.pump <- struct{}{}:
	default:
	}
}

// drainPending 把 overflow 与 mergeSlot 搬运到 events 通道供 Poll 消费。
// **非阻塞**：events 放不下的可靠事件保序留在 overflow（不丢）、可合并事件
// 放回 mergeSlot——Poll 是唯一消费者且与搬运同线程串行，先消费腾出空间、
// 高频事件流下逐轮追平，绝不卡住 Host 主循环。
func (w *Window) drainPending() {
	w.mu.Lock()
	ov := w.overflow
	w.overflow = nil
	var merged *inputEvent
	if w.mergeSlot != nil {
		merged = w.mergeSlot
		w.mergeSlot = nil
	}
	w.mu.Unlock()

	keep := -1 // 第一个放不下的可靠事件下标（其后整体保序保留）
	for i := range ov {
		select {
		case w.events <- ov[i]:
		default:
			keep = i
		}
		if keep >= 0 {
			break
		}
	}
	mergedKept := false
	if merged != nil {
		select {
		case w.events <- *merged:
		default:
			mergedKept = true
		}
	}
	w.mu.Lock()
	if keep >= 0 {
		// 保序放回：未搬完的可靠事件在前，接上搬运期间新到的溢出。
		w.overflow = append(ov[keep:], w.overflow...)
	}
	if mergedKept && w.mergeSlot == nil {
		w.mergeSlot = merged
	}
	w.mu.Unlock()
}

// consumeEvents 非阻塞消费 events 通道，逐条派发给 dispatcher（Host 主循环线程
// 执行——与绘制同线程串行，符合单一 UI Loop 的线程契约）。
func (w *Window) consumeEvents() {
	for {
		var ev inputEvent
		select {
		case ev = <-w.events:
		default:
			return
		}
		w.mu.Lock()
		fn := w.dispatcher
		w.mu.Unlock()
		if fn != nil {
			fn(ev.toPublic())
		}
	}
}

// toPublic 把 Rust wire 结构 inputEvent 转成对外的 InputEvent。
// 提取为独立方法以便单测覆盖全字段拷贝（漏拷字段会导致事件字段静默丢失）。
func (ev inputEvent) toPublic() InputEvent {
	return InputEvent{
		Kind: ev.Kind, NodeID: ev.NodeID, Event: ev.Event,
		Text: ev.Text, X: ev.X, Y: ev.Y, Mods: ev.Mods,
		Value: ev.Value, ScrollTop: ev.ScrollTop, ScrollLeft: ev.ScrollLeft,
		Width: ev.Width, Height: ev.Height,
		DeltaX: ev.DeltaX, DeltaY: ev.DeltaY, DeltaMode: ev.DeltaMode,
		Code: ev.Code, Repeat: ev.Repeat, Detail: ev.Detail, Buttons: ev.Buttons,
		RelatedTarget: ev.RelatedTarget, PointerID: ev.PointerID, PointerType: ev.PointerType,
		Pressure: ev.Pressure, IsPrimary: ev.IsPrimary,
		InputType: ev.InputType, Data: ev.Data, Checked: ev.Checked,
		TouchesJSON: ev.TouchesJSON, ChangedTouchesJSON: ev.ChangedTouchesJSON,
		DataTransfer: ev.DataTransfer, AnimationName: ev.AnimationName,
		PropertyName: ev.PropertyName, ElapsedTime: ev.ElapsedTime, PseudoElement: ev.PseudoElement,
		VisibilityState: ev.VisibilityState, Persisted: ev.Persisted,
		CurrentTime: ev.CurrentTime, Duration: ev.Duration, Volume: ev.Volume, Muted: ev.Muted,
		ClipboardData: ev.ClipboardData, CompositionData: ev.CompositionData,
		PathID: ev.PathID,
		CharIndex: charIndexFromWire(ev.CharIndex),
		HitNodeID: ev.HitNodeID,
		HitOwnerID: ev.HitOwnerID,
		HitProbe:  hitProbeFromWire(ev.HitProbe),
		HitInputID: ev.HitInputID,
		HitInputX:  ev.HitInputX,
	}
}

// charIndexFromWire 把 wire 的可选字级命中列转成对外 int：
// 未提供（老后端/非 pointer 事件）→ -1（core 回退几何命中）；命中第 0 列 → 0。
func charIndexFromWire(p *int) int {
	if p == nil {
		return -1
	}
	return *p
}

// hitProbeFromWire 把 wire 的可选探测标志转成对外 bool：
// 字段缺失（老后端）→ false（core 允许回退焦点）；显式 true/false → 原值。
func hitProbeFromWire(p *bool) bool {
	if p == nil {
		return false
	}
	return *p
}

// 编译期断言：Frame 契约 + 焦点能力 + P4 目标态的 Host 轮询驱动与唤醒注入。
var (
	_ app.FramePresenter = (*Window)(nil)
	_ app.Focuser        = (*Window)(nil)
	_ app.VideoStater    = (*Window)(nil)
	_ app.HostedWindow   = (*Window)(nil)
	_ app.IdleWaker      = (*Window)(nil)
)

// 全局注册表：C 回调的 ctx 是注册表 key（uintptr），避免把 Go 指针长期交给 C。
var (
	windows   = map[uintptr]*Window{}
	windowsMu sync.Mutex
	winSeq    uintptr = 1
)

// NewWindow 创建 Rust 后端窗口。
func NewWindow() *Window {
	// GRX3 能力探测（协议 minor>=3）：NodeID u64 直传编码。旧后端（探测失败
	// 或版本不满足）自动走 GRX1/GRX2 字符串编码，双版本兼容。
	_, minor, ok := parseProtocolVersion(cVersion())
	grx3 := ok && minor >= 3
	return &Window{
		events: make(chan inputEvent, 64),
		pump:   make(chan struct{}, 1),
		postCh: make(chan struct{}, 1),
		grx3:   grx3,
	}
}

// parseProtocolVersion 从 gx_window_version() 文本里解析 major.minor。
// 形如 "gxbackend-rust 0.2.0 (binary protocol)" → (0, 2, true)。
// Major 不一致拒绝启动；Minor 允许差异（新后端可兼容旧 Host 的能力子集）。
func parseProtocolVersion(s string) (major, minor int, ok bool) {
	// 找第一段 "数字.数字"。
	start := -1
	for i := 0; i < len(s); i++ {
		if s[i] >= '0' && s[i] <= '9' {
			start = i
			break
		}
	}
	if start < 0 {
		return 0, 0, false
	}
	i := start
	for i < len(s) && s[i] >= '0' && s[i] <= '9' {
		major = major*10 + int(s[i]-'0')
		i++
	}
	if i >= len(s) || s[i] != '.' {
		return 0, 0, false
	}
	i++
	minorStart := i
	for i < len(s) && s[i] >= '0' && s[i] <= '9' {
		minor = minor*10 + int(s[i]-'0')
		i++
	}
	if i == minorStart {
		return 0, 0, false
	}
	return major, minor, true
}

// decoratedC 把 WindowConfig.Decorated(*bool) 翻译成 C ABI 三态：
// -1 未设置(后端默认)，0 无边框，1 有边框。
func decoratedC(v *bool) int {
	if v == nil {
		return -1
	}
	if *v {
		return 1
	}
	return 0
}

// 期望的 Wire 协议主版本。Rust runtime 与 Go Adapter 独立成仓后，Major 不一致
// 必须在启动时直接拒绝，而不是靠双方手动同步文档（评审 P2 版本协商）。
const expectedProtocolMajor = 0

// Open 实现 app.Window。创建底层 Rust 窗口并注册事件回调。
//
// 线程模型（评审 P0）：事件循环由 Rust 后端在 gx_window_run 所在线程自管理，
// Go 侧不再 LockOSThread——旧实现锁定的调用线程与 Rust 事件循环线程根本不是同一条，
// 只会白白占用 OS 线程且给出错误的安全感。
func (w *Window) Open(cfg app.WindowConfig) error {
	// Wire 版本协商（评审 P2）：明确解析出不同 Major 时拒绝启动，防止 core 更新
	// 了 GRX2 而用户仍用旧版后端这种难排查的错配。Minor 差异放行（能力向后兼容）。
	// 字符串解析失败时放行——协议版本文本格式脆弱，不应因无法判断而阻塞启动。
	if major, minor, ok := parseProtocolVersion(cVersion()); ok && major != expectedProtocolMajor {
		// minor>=3 → 后端支持 GRX3（NodeID u64 直传）。旧后端自动走 GRX1/GRX2。
		_ = minor
		return fmt.Errorf("rustbackend: wire 协议不兼容: got %q (major=%d), want major=%d",
			cVersion(), major, expectedProtocolMajor)
	}
	w.cfg = cfg
	var handle unsafe.Pointer
	// cpuMode 建窗钩子：默认 nil（走 wgpu）。带 build tag gox_cpui 的
	// cpui_backend.go 注入 CPUI 建窗函数（引用 gx_window_new_cpui 符号），
	// 主构建不触碰该符号——静态库默认无 cpui feature 时也能干净链接。
	if w.cpuMode && cpuWindowNew != nil {
		handle = cpuWindowNew(cfg.Width, cfg.Height, cfg.Title,
			decoratedC(cfg.Decorated), cfg.Transparent, cfg.AlwaysOnTop, cfg.Opacity, !cfg.Hidden)
	} else {
		handle = cWindowNewEx(cfg.Width, cfg.Height, cfg.Title,
			decoratedC(cfg.Decorated), cfg.Transparent, cfg.AlwaysOnTop, cfg.Opacity, !cfg.Hidden)
	}
	if handle == nil {
		return fmt.Errorf("rustbackend: gx_window_new failed")
	}
	// 先注册事件回调再发布句柄到全局表：窗口一旦进入 windows 就可被
	// activeWindowHandle 取用，必须保证此时回调已就位。整个过程持写锁，
	// 与 Close 的写锁互斥（Open 与 Close 不应并发，但锁保证不变量）。
	w.leaseMu.Lock()
	w.mu.Lock()
	w.handle = handle
	w.mu.Unlock()
	windowsMu.Lock()
	key := winSeq
	winSeq++
	windows[key] = w
	w.regKey = key
	windowsMu.Unlock()
	cWindowSetEventCb(handle, key)
	w.leaseMu.Unlock()
	return nil
}

// BindApp 启用增量动作流（兼容旧 demo 调用）。Render 之后调用。
//
// 旧实现在此保存 App 引用并从中 TakeChanges；采用 Frame 契约后不再需要——Host 会把
// Changes 随 Frame 主动推给 Present。这里只负责打开变更记录并重置基线。参数保留以
// 维持 demo 源码兼容（调用方可传 nil）。
func (w *Window) BindApp(app *app.App) {
	w.mu.Lock()
	w.hasBase = false // 重新建基线
	w.lastVersion = 0 // 版本序列随新树重置
	w.mu.Unlock()
	if app != nil {
		app.EnableChanges()
	}
}

// Present 实现 app.FramePresenter：首帧全量快照，后续用 frame.Changes 发增量。
// 后端不再反向访问 App——Changes 由 Host 随帧交付。
//
// 镜像一致性契约（Rust 后端评审 P0/P1）：
//   - 只有 cWindowDraw 成功才推进 hasBase/lastVersion；失败立即回退 hasBase，
//     下一帧用 Root 全量重建，杜绝「Go 以为有基线、Rust 实际没有」的永久错配。
//   - Version 必须严格递增 1；跳号/回退/重复视为丢帧，强制全量同步。
//   - 无变化且已有基线时不发送任何数据（避免空帧触发整棵树重序列化）。
func (w *Window) Present(frame *app.Frame) error {
	if frame == nil || frame.Root == nil {
		return nil
	}
	// P0 UAF 修复：先取租约（leaseMu→mu 锁序），cWindowTakeFullSync/draw 全程
	// 受租约保护，Close 的 destroy 必须等待本帧提交完成。
	handle, ok := w.leaseHandle()
	if !ok {
		return nil
	}
	defer w.releaseLease()
	root := frame.Root
	w.mu.Lock()
	defer w.mu.Unlock()

	// 过载恢复（BACKEND_ARCHITECTURE_V2 §六.2）：Rust FrameQueue 过载背压丢弃
	// 了未消费增量帧——镜像停在更早版本，但 Go 的 Version 看起来仍连续，
	// 下面的跳号检查发现不了。必须显式查询（读后清零）并强制本帧全量重建。
	if w.drawFn == nil && cWindowTakeFullSync(handle) == 1 {
		frame.FullSync = true
	}

	// 版本连续性：有基线时 Version 必须恰好 +1，否则镜像可能已失步，强制全量重建。
	needFull := false
	if w.hasBase && frame.Version > 0 && frame.Version != w.lastVersion+1 {
		needFull = true
	}
	fullSync := frame.FullSync || needFull || !w.hasBase

	// 无变化且基线完好且无需全量：不发数据。
	// 注意仍要推进 lastVersion——Host 每帧都递增 Version，跳过会让下一帧被误判丢帧。
	if w.hasBase && !fullSync && len(frame.Changes) == 0 {
		w.lastVersion = frame.Version
		return nil
	}

	var data []byte
	var err error
	if !fullSync && len(frame.Changes) > 0 {
		// GRX3 优先（id u64 直传）；无法编码（非数字 id 等）回退全量快照。
		var delta []byte
		var ok bool
		if w.grx3 {
			delta, ok = serializeDeltaV3(frame.Changes, root, uint32(w.cfg.Width), uint32(w.cfg.Height))
		} else {
			delta, ok = serializeDelta(frame.Changes, root, uint32(w.cfg.Width), uint32(w.cfg.Height))
		}
		if ok {
			data = delta
		}
	}
	if data == nil {
		if w.grx3 {
			data, err = serializeFrameBinV3(root, uint32(w.cfg.Width), uint32(w.cfg.Height))
		} else {
			data, err = serializeFrameBin(root, uint32(w.cfg.Width), uint32(w.cfg.Height))
		}
		if err != nil {
			return fmt.Errorf("rustbackend: serialize frame: %w", err)
		}
	}

	if p := os.Getenv("GX_DUMP_FRAME"); p != "" {
		w.dumpSeq++
		_ = os.WriteFile(fmt.Sprintf("%s-%04d.bin", p, w.dumpSeq), data, 0o644)
	}

	// 只有 draw 成功才确认基线；失败回退让下一帧全量重建。
	if rc := w.draw(handle, data); rc != 0 {
		w.hasBase = false
		return fmt.Errorf("rustbackend: gx_window_draw rc=%d", rc)
	}
	w.hasBase = true
	w.lastVersion = frame.Version
	return nil
}

// draw 是 cWindowDraw 的窄封装，仅为测试注入留钩子；生产路径零开销直通 cgo。
// handle 由调用方（Present）在租约内取得后传入，避免此处再读可能已失效的字段。
func (w *Window) draw(handle unsafe.Pointer, data []byte) int {
	if w.drawFn != nil {
		return w.drawFn(data)
	}
	return cWindowDraw(handle, data)
}

// Draw 实现 app.Window 的兼容路径：未走 Frame 契约时每帧发全量快照。
// App 检测到本后端实现 FramePresenter 后会优先调用 Present，故正常路径不会到这里；
// 保留它是为了满足 app.Window 接口（需要一个 Draw 方法）。
func (w *Window) Draw(root *scene.Node) error {
	// 兼容路径无 Version/Changes 概念，强制全量快照（与旧行为一致）。
	return w.Present(&app.Frame{Root: root, FullSync: true})
}

// Run 实现 app.Window：P4 目标态下退化为 no-op——窗口由 Host 主循环经
// Poll 驱动（winit pump_events 嵌入泵），不再有自驱阻塞事件循环。
// 直接 app.Open + app.Run 的旧单窗口路径对本后端不再可用：请走
// app.Use(Backend) → Handle.Render / Handle.Run 的 Host 接入。
func (w *Window) Run() error { return nil }

// Poll 实现 app.HostedWindow：非阻塞泵一轮 winit 事件，随后消费回调线程
// 投递的事件并派发。错误/panic 由 Host 归因熔断本窗口。
func (w *Window) Poll() error {
	pollT0 := time.Now()
	defer func() {
		if pollDebug {
			if d := time.Since(pollT0); d > 100*time.Millisecond {
				fmt.Printf("[poll-slow] Poll 耗时 %.0fms\n", d.Seconds()*1000)
			}
		}
	}()
	// P0 UAF 修复：租约覆盖 cWindowPoll 全程，Close 的 destroy 必须等本轮 pump 完成。
	handle, ok := w.leaseHandle()
	if !ok {
		if w.isClosed() {
			return nil // 已关闭：Host 主循环随后把它逐出，Poll 保持幂等安全
		}
		return fmt.Errorf("rustbackend: window not opened")
	}
	tPump0 := time.Now()
	rc := cWindowPoll(handle)
	if pollDebug {
		if d := time.Since(tPump0); d > 100*time.Millisecond {
			fmt.Printf("[poll-slow] cWindowPoll 耗时 %.0fms\n", d.Seconds()*1000)
		}
	}
	w.releaseLease()
	if rc == 2 {
		return fmt.Errorf("rustbackend: gx_window_pump 内部错误（panic）")
	}
	w.mu.Lock()
	w.pumped = true
	if rc == 0 {
		w.closeRequested = true
	}
	w.mu.Unlock()
	// 泵期间 Rust 回调线程投递的事件：先消费腾空间，再搬运溢出/合并槽，
	// 最后把追平的新事件一并派发（顺序：可靠事件 FIFO 不乱）。
	w.consumeEvents()
	w.drainPending()
	w.consumeEvents()
	// Run 已是 no-op（P4 目标态 Host 唯一 UI 主循环），pump/postCh 均无读者
	// ——postQ 只能在这里排空。漏掉这一步会让 Post 的任务（Dispatch 更新、
	// E2E 快照钩子、输入触发的 Signal 写入）永久滞留，表现为输入断流。
	w.drainPosts()
	w.pollFrameClock()
	// GX_POLL_DEBUG=1：泵频诊断——每 2s 打印泵速率，区分「宿主泵不动」
	// 还是「泵快但 RedrawRequested 没兑现」。
	if pollDebug {
		pollCount.Add(1)
		pollLast.mu.Lock()
		d := time.Since(pollLast.PrintAt)
		if d >= 2*time.Second {
			n := pollCount.Swap(0)
			pollLast.PrintAt = time.Now()
			pollLast.mu.Unlock()
			fmt.Printf("[poll-debug] %.1f/s (%d 次/%.1fs)\n", float64(n)/d.Seconds(), n, d.Seconds())
		} else {
			pollLast.mu.Unlock()
		}
	}
	return nil
}

// 泵频诊断状态（GX_POLL_DEBUG=1 启用）。
var pollDebug = os.Getenv("GX_POLL_DEBUG") != ""
var pollCount atomic.Int64
var pollLast = struct {
	mu      sync.Mutex
	PrintAt time.Time
}{}

// ShouldClose 实现 app.HostedWindow：pump 返回 Exit（用户点了关闭按钮 /
// gx_window_close 请求退出）或窗口已关闭时为 true，Host 据此 CloseWindow。
func (w *Window) ShouldClose() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.closeRequested || w.closed
}

// SetDispatcher 注册事件分派器：把 Rust 回传事件映射到场景树节点。
// 典型实现：按 ev.NodeID 找节点 → node.DispatchBubble(ev.Event, ctx)。
func (w *Window) SetDispatcher(fn func(ev InputEvent)) {
	w.mu.Lock()
	w.dispatcher = fn
	w.mu.Unlock()
}

// Post 实现 app.UIExecutor：把任务投递到 Run 事件泵 goroutine 执行。
//
// 语义与 skia 装配层的 loop.Queue 一致：任务只入队、绝不在调用栈执行，
// 统一由 Run 的 select 循环 drain——保证绘制回调、后台 Dispatch 与 Rust
// 事件处理天然串行（UI 线程亲和性）。Run 未启动时任务排队等待；Close 后
// 拒绝。postCh 仅做非阻塞唤醒信号（与 pump 互不干扰），postQ 本身无界不丢。
func (w *Window) Post(fn func()) error {
	if fn == nil {
		return fmt.Errorf("rustbackend: Post 回调不能为 nil")
	}
	w.mu.Lock()
	if w.postCh == nil {
		w.mu.Unlock()
		return fmt.Errorf("rustbackend: 窗口未初始化（须经 NewWindow 构造）")
	}
	if w.closed {
		w.mu.Unlock()
		return fmt.Errorf("rustbackend: 窗口已关闭，拒绝新任务")
	}
	w.postQ = append(w.postQ, fn)
	w.mu.Unlock()
	select {
	case w.postCh <- struct{}{}:
	default: // 已有唤醒信号在途，无需重复
	}
	return nil
}

// drainPosts 执行当前排队的全部 Post 任务（FIFO）。只在 Run 事件泵 goroutine
// 调用（drain 期间新到的任务追加到 postQ，由下一轮循环取走，不在持锁态执行
// 回调——回调可能写 signal 触发再入队）。
func (w *Window) drainPosts() {
	for {
		w.mu.Lock()
		if len(w.postQ) == 0 {
			w.mu.Unlock()
			return
		}
		fns := w.postQ
		w.postQ = nil
		w.mu.Unlock()
		for _, fn := range fns {
			fn()
		}
	}
}

// Focus 实现 app.Focuser：把 ref 句柄的命令式聚焦意图注入事件通道，
// 走与「点击输入框」完全相同的 focus 事件闭环：
//
//	Focus(id) → w.events → Run → Dispatcher → widgets.Focus(node)
//
// 应用只需在 SetDispatcher 的处理器里对 "focus" 事件调用 widgets.Focus
// （demo 已如此处理原生点击焦点），无需为 ref 另写一套焦点逻辑。Focuser
// 因此不引入第二套焦点状态，也不依赖组件库——事件分派权始终在应用层。
//
// 非阻塞投递：focus 是可靠事件，走统一 postEvent——通道满时进无界溢出队列，
// 不丢弃、不阻塞调用方，与 goEventBridge 的分级策略一致。
func (w *Window) Focus(id scene.NodeID) {
	if w.events == nil {
		return // 零值 Window（测试构造）
	}
	w.postEvent(inputEvent{Kind: "focus", NodeID: id.String()})
}

// VideoState 实现 app.VideoStater：从 Rust 解码器读 video 节点实时播放状态。
// 无解码器 / 无原生 handle（零值测试窗口）时返回 ok=false，Element 回退 Props。
func (w *Window) VideoState(id scene.NodeID) (scene.VideoState, bool) {
	if id == scene.NoNode {
		return scene.VideoState{}, false
	}
	if _, ok := w.leaseHandle(); !ok {
		return scene.VideoState{}, false
	}
	defer w.releaseLease()
	return parseVideoStateJSON(cVideoState(id.String()))
}

// parseVideoStateJSON 解析 Rust gx_video_state 返回的 JSON；空串/非法 JSON 降级 ok=false。
func parseVideoStateJSON(raw string) (scene.VideoState, bool) {
	if raw == "" {
		return scene.VideoState{}, false
	}
	var d struct {
		CurrentTime  float64 `json:"currentTime"`
		Duration     float64 `json:"duration"`
		Volume       float64 `json:"volume"`
		PlaybackRate float64 `json:"playbackRate"`
		Paused       bool    `json:"paused"`
		Ended        bool    `json:"ended"`
		Muted        bool    `json:"muted"`
		Loop         bool    `json:"loop"`
	}
	if err := json.Unmarshal([]byte(raw), &d); err != nil {
		return scene.VideoState{}, false
	}
	return scene.VideoState{
		CurrentTime:  d.CurrentTime,
		Duration:     d.Duration,
		Volume:       d.Volume,
		PlaybackRate: d.PlaybackRate,
		Paused:       d.Paused,
		Ended:        d.Ended,
		Muted:        d.Muted,
		Loop:         d.Loop,
	}, true
}

// AudioState 实现 app.AudioStater：从 Rust 播放器读 audio 节点实时播放状态。
func (w *Window) AudioState(id scene.NodeID) (scene.AudioState, bool) {
	if id == scene.NoNode {
		return scene.AudioState{}, false
	}
	if _, ok := w.leaseHandle(); !ok {
		return scene.AudioState{}, false
	}
	defer w.releaseLease()
	return parseAudioStateJSON(cAudioState(id.String()))
}

// parseAudioStateJSON 解析 Rust gx_audio_state 返回的 JSON；空串/非法 JSON 降级 ok=false。
func parseAudioStateJSON(raw string) (scene.AudioState, bool) {
	if raw == "" {
		return scene.AudioState{}, false
	}
	var d struct {
		CurrentTime  float64 `json:"currentTime"`
		Duration     float64 `json:"duration"`
		Volume       float64 `json:"volume"`
		PlaybackRate float64 `json:"playbackRate"`
		Paused       bool    `json:"paused"`
		Ended        bool    `json:"ended"`
		Muted        bool    `json:"muted"`
		Loop         bool    `json:"loop"`
	}
	if err := json.Unmarshal([]byte(raw), &d); err != nil {
		return scene.AudioState{}, false
	}
	return scene.AudioState{
		CurrentTime:  d.CurrentTime,
		Duration:     d.Duration,
		Volume:       d.Volume,
		PlaybackRate: d.PlaybackRate,
		Paused:       d.Paused,
		Ended:        d.Ended,
		Muted:        d.Muted,
		Loop:         d.Loop,
	}, true
}

// SetIMEAllowed 按焦点开关 IME（P1-3）：应用只在文本输入节点获焦时传 true，
// 失焦传 false。旧版建窗即全窗口开启 IME，画布/按钮焦点也吞键、候选窗乱飘。
// 这是命令式下发（Go→Rust），与 IME 事件回投（Rust→Go）是两个方向。
// 零值 Window（测试）安全 no-op。
func (w *Window) SetIMEAllowed(on bool) {
	handle, ok := w.leaseHandle()
	if !ok {
		return
	}
	defer w.releaseLease()
	_ = cWindowSetIMEAllowed(handle, on)
}

// SetVisible 显示/隐藏窗口（不销毁）：surface 与事件循环保持存活。
// 预热待命窗口（截图/贴图类工具）在触发时用它立即上屏，零建窗成本。
//
// 实现走 w.Post 排到事件泵线程执行：winit 的 X11 后端从非事件循环线程
// 调 set_visible 会在 XMapRaised 撞 BadMatch panic（X11 窗口操作必须
// 与事件循环同线程）。零值 Window（测试）安全 no-op。
func (w *Window) SetVisible(on bool) {
	w.Post(func() {
		handle, ok := w.leaseHandle()
		if !ok {
			return
		}
		defer w.releaseLease()
		_ = cWindowSetVisible(handle, on)
	})
}

// SetIMECursorArea 下发 IME 候选框锚点（P1-3）：caret 的物理像素矩形
// (x, y, w, h)。应用应在输入框 focus / 光标移动时用输入节点的屏幕盒换算下发，
// winit 据此把系统输入法候选窗定位到光标处（修复候选窗固定在左上角）。
// 零值 Window（测试）安全 no-op。
func (w *Window) SetIMECursorArea(x, y, width, height float32) {
	handle, ok := w.leaseHandle()
	if !ok {
		return
	}
	defer w.releaseLease()
	_ = cWindowSetIMECursorArea(handle, x, y, width, height)
}

// InputEvent 是导出给业务的事件类型。
type InputEvent struct {
	Kind       string // "click" / "pointer_down" / "pointer_up" / "pointer_move" / "wheel" / "key" / "ime_preedit" / "ime_commit" / "focus" / "backspace" / "ime_enabled" / "scroll" / "submit" / "input" / "resize"
	NodeID     string
	Event      string  // click: 事件名；pointer: "left"；key: "down"/"repeat"
	Text       string  // ime 文本 / key: 键名（"Left"/"Home"/"a"…）
	X          float32 // 点击/指针坐标；wheel: 行增量
	Y          float32
	Mods       string  // 修饰键（key/pointer）：空串或 "ctrl+shift+alt+super" 的子串
	Value      string  // onInput/onChange 控件值
	ScrollTop  float32 // onScroll 垂直偏移
	ScrollLeft float32 // onScroll 水平偏移
	Width      float32 // onResize 视口宽
	Height     float32 // onResize 视口高

	DeltaX        float32 // onWheel 水平滚动量
	DeltaY        float32 // onWheel 垂直滚动量
	DeltaMode     int     // onWheel 单位：0=像素 1=行 2=页
	Code          string  // 键盘物理键码
	Repeat        bool    // 键盘长按重复
	Detail        int     // 鼠标连击计数
	Buttons       int     // 鼠标按键位掩码
	RelatedTarget string  // 焦点/移入移出相关目标 ID
	PointerID     int     // 指针 ID
	PointerType   string  // "mouse"/"pen"/"touch"
	Pressure      float32 // 指针压力 0..1
	IsPrimary     bool    // 是否主指针
	InputType     string  // beforeInput 输入类型
	Data          string  // beforeInput 插入文本
	Checked       bool    // change 选中态
	// PathID 是 SVG 元素精确点击时由 Rust ID 颜色缓冲反查出的图元 id（<path id>）。
	// 桥接层写入 SyntheticEvent["pathId"]，业务 handler 据此区分点中的 SVG 图元。
	PathID string `json:"path_id,omitempty"`

	// CharIndex 是字级命中：Rust 用渲染层 cluster 表二分出点击落在文本第几个 rune（行内列）。
	// 仅 pointer_down / pointer_move 携带（>=0 有效），-1 表示未提供，core 回退旧路径。
	CharIndex int `json:"char_index,omitempty"`

	// HitNodeID 是字级命中的文本节点 id（十进制串），与 CharIndex 成对回传。
	// core 据此沿祖先链反查命中的是哪个 Input 实例，解决多输入框跨框错配。
	// 空串表示未提供（编辑器/老 wire/非文本命中）。
	HitNodeID string `json:"hit_node_id,omitempty"`

	// HitOwnerID 是命中文本所属的编辑器行节点 id（data-line 的 gx-editor-row），
	// core 与几何命中行盒 nid 比对做归属校验；空串/"0"=非编辑器行/老 wire。
	HitOwnerID string `json:"hit_owner_id,omitempty"`

	// HitProbe 表示本次 pointer 事件由渲染层做过字级命中探测（新后端恒 true）。
	// core 据此决定反查不到 Input 时是否回退焦点：仅老 wire（false）回退。
	HitProbe bool `json:"hit_probe,omitempty"`

	// HitInputID 是命中的 Input 容器节点 id（矩形含尾部空白），与 HitNodeID（字级文本节点）区分。
	// 点击文字尾部空白字级命中失败但仍在容器内时，core 据此定位该 Input 并用 HitInputX 走几何列。
	// 空串表示不在任何 Input 容器内（普通 Text / 空白 / 老 wire）。
	HitInputID string `json:"hit_input_id,omitempty"`

	// HitInputX 是点击相对命中 Input 容器左缘的 x 像素，供 core 几何列计算；-1=未提供。
	HitInputX float64 `json:"hit_input_x,omitempty"`

	// TouchesJSON / ChangedTouchesJSON 为触点 JSON 数组，EventContext 解析成 []scene.TouchPoint。
	TouchesJSON        string
	ChangedTouchesJSON string

	// 全量事件扩展字段（对齐 scene.EventField*）。
	DataTransfer    string  // drag/drop 序列化数据
	AnimationName   string  // animation* 动画名
	PropertyName    string  // transition* 过渡属性名
	ElapsedTime     float32 // animation*/transition* 已运行秒数
	PseudoElement   string  // animation*/transition* 伪元素
	VisibilityState string  // visibilityChange 可见性状态
	Persisted       bool    // pageShow/pageHide bfcache 标记
	CurrentTime     float32 // 媒体当前时间
	Duration        float32 // 媒体总时长
	Volume          float32 // 媒体音量
	Muted           bool    // 媒体静音
	ClipboardData   string  // copy/cut/paste 剪贴板文本
	CompositionData string  // composition* 组合文本

	// 统一文本输入协议（UTF-8 byte offset；与 Rust protocol::InputEvent 对齐）。
	// session_id/seq/revision 三者职责分离：聚焦会话 / 会话内事件序 / 文本状态版本。
	// 必须显式声明 snake_case json tag：Rust serde 发的是 snake_case，
	// encoding/json 对无 tag 字段按 Go 字段名匹配，无法命中 snake_case（此前一直是零值）。
	SessionID   uint64 `json:"session_id,omitempty"`
	Seq         uint64 `json:"seq,omitempty"`
	Revision    uint64 `json:"revision,omitempty"`
	MarkedStart int32  `json:"marked_start,omitempty"` // Preedit 替换的文档范围起止（byte），-1 表示由 Core 维护
	MarkedEnd   int32  `json:"marked_end,omitempty"`
	SelStart    int32  `json:"sel_start,omitempty"` // Composition 内部选区 / OS 反向选区（byte），-1 表示无
	SelEnd      int32  `json:"sel_end,omitempty"`
	DeleteBefore int32 `json:"delete_before,omitempty"` // DeleteSurroundingText：删除光标前/后字节数
	DeleteAfter  int32 `json:"delete_after,omitempty"`
}

// EventContext 把 Rust 回投的 InputEvent 转成统一合成事件上下文，供业务一行派发到
// 场景树（node.DispatchBubble(ev.Event, ctx)）。字段按 scene.EventField* 约定填入，
// 与 Skia/Web 端口径一致，业务 handler 只读 SyntheticEvent 即可跨后端复用。
func (ev InputEvent) EventContext(target *scene.Node) scene.EventContext {
	native := ev.Event
	if native == "" {
		// 兜底：click → onClick（首字母大写，NormalizeEventName 才会去 on 前缀）。
		k := ev.Kind
		if k == "" {
			k = "click"
		}
		native = "on" + strings.ToUpper(k[:1]) + k[1:]
	}
	se := scene.NewSyntheticEvent(native, target, ev)
	se.X, se.Y = float64(ev.X), float64(ev.Y)
	if ev.Kind == "key" {
		se.Key = ev.Text // key 类事件：Text 存键名；IME 类事件 Text 是输入文本，不填 Key
	}
	if ev.Value != "" {
		se.SetData(scene.EventFieldValue, ev.Value)
	}
	if ev.Kind == "scroll" || ev.Kind == "wheel" {
		se.SetData(scene.EventFieldScrollTop, float64(ev.ScrollTop))
		se.SetData(scene.EventFieldScrollLeft, float64(ev.ScrollLeft))
	}
	if ev.Kind == "resize" {
		se.SetData(scene.EventFieldWidth, float64(ev.Width))
		se.SetData(scene.EventFieldHeight, float64(ev.Height))
	}
	// 核心交互事件扩展字段（与 Skia/Web 同口径）。
	if ev.DeltaX != 0 || ev.DeltaY != 0 || ev.DeltaMode != 0 {
		se.SetData(scene.EventFieldDeltaX, float64(ev.DeltaX))
		se.SetData(scene.EventFieldDeltaY, float64(ev.DeltaY))
		se.SetData(scene.EventFieldDeltaMode, float64(ev.DeltaMode))
	}
	if ev.Code != "" {
		se.SetData(scene.EventFieldCode, ev.Code)
	}
	if ev.Repeat {
		se.SetData(scene.EventFieldRepeat, true)
	}
	if ev.Detail != 0 || ev.Buttons != 0 {
		se.SetData(scene.EventFieldDetail, float64(ev.Detail))
		se.SetData(scene.EventFieldButtons, float64(ev.Buttons))
	}
	if ev.RelatedTarget != "" {
		se.SetData(scene.EventFieldRelatedTarget, ev.RelatedTarget)
	}
	if ev.PointerID != 0 || ev.PointerType != "" || ev.Pressure != 0 || ev.IsPrimary {
		se.SetData(scene.EventFieldPointerID, float64(ev.PointerID))
		se.SetData(scene.EventFieldPointerType, ev.PointerType)
		se.SetData(scene.EventFieldPressure, float64(ev.Pressure))
		se.SetData(scene.EventFieldIsPrimary, ev.IsPrimary)
	}
	if ev.InputType != "" || ev.Data != "" {
		se.SetData(scene.EventFieldInputType, ev.InputType)
		se.SetData(scene.EventFieldInputData, ev.Data)
	}
	if scene.NormalizeEventName(native).Is(scene.EvChange) {
		se.SetData(scene.EventFieldChecked, ev.Checked)
	}
	if ev.TouchesJSON != "" || ev.ChangedTouchesJSON != "" {
		se.SetData(scene.EventFieldTouches, parseTouchPoints(ev.TouchesJSON))
		se.SetData(scene.EventFieldChangedTouches, parseTouchPoints(ev.ChangedTouchesJSON))
	}
	// 全量事件扩展字段（与 Skia/Web 同口径，只写有值的字段）。
	if ev.DataTransfer != "" {
		se.SetData(scene.EventFieldDataTransfer, ev.DataTransfer)
	}
	if ev.AnimationName != "" {
		se.SetData(scene.EventFieldAnimationName, ev.AnimationName)
	}
	if ev.PropertyName != "" {
		se.SetData(scene.EventFieldPropertyName, ev.PropertyName)
	}
	if ev.ElapsedTime != 0 {
		se.SetData(scene.EventFieldElapsedTime, float64(ev.ElapsedTime))
	}
	if ev.PseudoElement != "" {
		se.SetData(scene.EventFieldPseudoElement, ev.PseudoElement)
	}
	if ev.VisibilityState != "" {
		se.SetData(scene.EventFieldVisibilityState, ev.VisibilityState)
	}
	if ev.Persisted {
		se.SetData(scene.EventFieldPersisted, true)
	}
	if ev.CurrentTime != 0 {
		se.SetData(scene.EventFieldCurrentTime, float64(ev.CurrentTime))
	}
	if ev.Duration != 0 {
		se.SetData(scene.EventFieldDuration, float64(ev.Duration))
	}
	if ev.Volume != 0 {
		se.SetData(scene.EventFieldVolume, float64(ev.Volume))
	}
	if ev.Muted {
		se.SetData(scene.EventFieldMuted, true)
	}
	if ev.ClipboardData != "" {
		se.SetData(scene.EventFieldClipboardData, ev.ClipboardData)
	}
	if ev.CompositionData != "" {
		se.SetData(scene.EventFieldCompositionData, ev.CompositionData)
	}
	// SVG 精确点击：暴露命中的图元 id（无对应 gox-core EventField 常量，直接用 key）。
	if ev.PathID != "" {
		se.SetData("pathId", ev.PathID)
	}
	return scene.EventContext{Raw: ev, Synthetic: se}
}

// touchWire 是 Rust 触点 JSON 元素（与 protocol::InputEvent.touches_json 约定）。
type touchWire struct {
	ID       float64 `json:"id"`
	X        float64 `json:"x"`
	Y        float64 `json:"y"`
	PageX    float64 `json:"pageX"`
	PageY    float64 `json:"pageY"`
	RadiusX  float64 `json:"radiusX"`
	RadiusY  float64 `json:"radiusY"`
	Force    float64 `json:"force"`
	TargetID string  `json:"targetId"`
}

// parseTouchPoints 把触点 JSON 数组解析成统一结构；空串/坏 JSON 返回 nil（可选字段）。
func parseTouchPoints(s string) []scene.TouchPoint {
	if s == "" {
		return nil
	}
	var wire []touchWire
	if err := json.Unmarshal([]byte(s), &wire); err != nil {
		return nil
	}
	out := make([]scene.TouchPoint, 0, len(wire))
	for _, t := range wire {
		out = append(out, scene.TouchPoint{
			ID: t.ID, X: t.X, Y: t.Y, PageX: t.PageX, PageY: t.PageY,
			RadiusX: t.RadiusX, RadiusY: t.RadiusY, Force: t.Force, TargetID: t.TargetID,
		})
	}
	return out
}

// FrameClock 返回统一帧时钟（BACKEND_ARCHITECTURE_V2 阶段 1）：惰性创建。
// wake 经 SetWakeHook 注入的 Host 空闲打断即时唤醒主循环（RequestFrame 不受
// idleWait 轮询间隔量化）；宿主在 Run 事件泵每轮 Poll 派发绘制（App.SetFrameClock
// 接线后 Signal 更新合并成一帧、无变化零绘制）。必须在 Run 前接线生效。
func (w *Window) FrameClock() scheduler.FrameClock {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.frameClock == nil {
		w.frameClock = scheduler.NewLoopClock(
			w.wakeHost, // wake：即时打断 Host 主循环空闲等待
			func() time.Duration { return time.Duration(time.Now().UnixNano()) },
		)
	}
	return w.frameClock
}

// SetWakeHook 实现 app.IdleWaker（P4）：Host 装配窗口时注入主循环空闲打断
// 函数（h.wakeUp，非阻塞、容量 1 合并）。fn 为 nil 表示解除注入。
func (w *Window) SetWakeHook(fn func()) {
	w.mu.Lock()
	w.wakeHook = fn
	w.mu.Unlock()
}

// SetEventHook 注入 inspector 事件观察回调（调试专用，nil 解除）。
// 每个从 Rust 上来的事件在 postEvent 入口同步调用 fn；实现必须非阻塞。
// 普通发布路径不调用本方法，eventHook 恒为 nil，零开销。
func (w *Window) SetEventHook(fn func(kind, nodeID, event string, x, y float32)) {
	w.eventHook = fn
}

// wakeHost 是帧时钟的 wake 注入点：优先走 Host 注入的 wakeHook（即时打断
// idleWait）；未注入（窗口未纳入 Host / 独立使用）时退化为非阻塞 pump 信号
// ——P4 前 pump 由自驱 Run 消费，P4 目标态无读者时为空操作。任何路径都不阻塞：
// 历史上此处的阻塞发送曾在 pump 无读者时把 UI 线程永久卡死（fpsbench 第二帧
// 死锁），wake 必须保持「只提示、不等待」语义。
func (w *Window) wakeHost() {
	w.mu.Lock()
	hook := w.wakeHook
	w.mu.Unlock()
	if hook != nil {
		hook()
		return
	}
	select {
	case w.pump <- struct{}{}:
	default:
	}
}

// pollFrameClock 在 Run 事件泵每轮调用：帧时钟 pending 则派发一次 OnFrame
// （App 内部 drawNowErr → Present → Rust 渲染）。未接线 SetFrameClock 时零开销。
func (w *Window) pollFrameClock() {
	w.mu.Lock()
	clock := w.frameClock
	w.mu.Unlock()
	if clock != nil {
		clock.Poll()
	}
}

// DebugWindowSize 供 GUI E2E 快照读取窗口真实逻辑尺寸（点）。
// 尺寸真相源在 Rust 渲染端 hub.config（winit Resized 事件实时更新），Go 侧
// w.cfg 只是创建时的初始配置——窗口被 resize 后是陈旧的（E2E resize 断言
// 读它永远拿到初始值）。debug_info JSON 的 win_w/win_h 来自 provider 实时
// 查询，这里读它；窗口尚未泵帧时回退到创建配置。
func (w *Window) DebugWindowSize() (int, int) {
	if handle, ok := w.leaseOpened(); ok {
		raw := cDebugInfo(handle)
		w.releaseLease()
		if raw != "" {
			var info struct {
				WinW float32 `json:"win_w"`
				WinH float32 `json:"win_h"`
			}
			if json.Unmarshal([]byte(raw), &info) == nil && info.WinW > 0 && info.WinH > 0 {
				return int(info.WinW), int(info.WinH)
			}
		}
	}
	cfg := w.Config()
	return cfg.Width, cfg.Height
}

// DebugAllBoxes 导出最近一帧全部命中框（x/y/w/h + label/testid/kind），供
// E2E 按文案动态定位（与旧 skia glwindow 同语义）。数据来自 Rust 渲染端
// gx_window_debug_info（镜像树反查节点文本），未泵过事件循环时返回 nil。
func (w *Window) DebugAllBoxes() []map[string]any {
	handle, ok := w.leaseOpened()
	if !ok {
		return nil
	}
	defer w.releaseLease()
	raw := cDebugInfo(handle)
	if raw == "" {
		return nil
	}
	var info struct {
		WinW  float32          `json:"win_w"`
		WinH  float32          `json:"win_h"`
		Boxes []map[string]any `json:"boxes"`
	}
	if json.Unmarshal([]byte(raw), &info) != nil {
		return nil
	}
	return info.Boxes
}

// DebugPerf 导出最近帧的性能采样（CPU 耗时 / 图元数 / FPS 汇总，JSON 原文）。
// 仅 GX_INSPECT=1 时 Rust 侧采集；未启用时返回 enabled:false。
// 只读采样缓冲，不触碰场景树、不请求重绘。limit 为要拉取的帧数（0 用默认）。
func (w *Window) DebugPerf(limit uint32) string {
	handle, ok := w.leaseOpened()
	if !ok {
		return ""
	}
	defer w.releaseLease()
	return cPerfInfo(handle, limit)
}

// DebugMem 导出最近的内存采样（RSS / 场景树节点数，JSON 原文）。
// 仅 GX_INSPECT=1 时 Rust 侧采集；未启用时返回 enabled:false。
// 只读环形缓冲，不遍历场景树、不请求重绘。limit 为要拉取的样本数（0 用默认）。
func (w *Window) DebugMem(limit uint32) string {
	handle, ok := w.leaseOpened()
	if !ok {
		return ""
	}
	defer w.releaseLease()
	return cMemInfo(handle, limit)
}

// SetInspector 让 Rust 渲染层高亮指定节点（inspector 联动调试）。
// nodeID 可为十进制 nid 字符串或旧字符串 id；未找到/窗口未开返回 false。
// 蒙层盖在场景图元最上层，坐标取运行时显示盒，天然对齐 DPI/缩放。
func (w *Window) SetInspector(nodeID string) bool {
	handle, ok := w.leaseOpened()
	if !ok {
		return false
	}
	defer w.releaseLease()
	return cInspectorSet(handle, nodeID) == 0
}

// ClearInspector 清除 inspector 蒙层。inspector 连接断开时调用，蒙层下一帧消失。
func (w *Window) ClearInspector() bool {
	handle, ok := w.leaseOpened()
	if !ok {
		return false
	}
	defer w.releaseLease()
	return cInspectorClear(handle) == 0
}

// NodeProps 读取节点当前生效属性（原始 props + Inspector 编辑覆盖），JSON 对象原文。
// 窗口未开或节点未找到返回 "{}"。
func (w *Window) NodeProps(nodeID string) string {
	handle, ok := w.leaseOpened()
	if !ok {
		return "{}"
	}
	defer w.releaseLease()
	return cNodeProps(handle, nodeID)
}

// SetNodeProp 实时编辑节点属性（Inspector 属性面板写回）。覆盖值每帧打到临时树，
// 不受应用下发的帧数据影响；立即重绘生效。nodeID 为 nid 字符串或旧 id。
func (w *Window) SetNodeProp(nodeID, key, value string) bool {
	handle, ok := w.leaseOpened()
	if !ok {
		return false
	}
	defer w.releaseLease()
	return cSetProp(handle, nodeID, key, value) == 0
}

// ClearNodeProp 恢复节点的某个属性为应用原值（撤销编辑）。
func (w *Window) ClearNodeProp(nodeID, key string) bool {
	handle, ok := w.leaseOpened()
	if !ok {
		return false
	}
	defer w.releaseLease()
	return cClearProp(handle, nodeID, key) == 0
}

// ClearAllNodeProps 撤销所有属性编辑（Inspector 断连时恢复全部原值）。
func (w *Window) ClearAllNodeProps() {
	if handle, ok := w.leaseOpened(); ok {
		defer w.releaseLease()
		cClearAllProps(handle)
	}
}

// SetRepaintFlash 开关 Inspector 重绘闪烁：开启后发生重绘的节点闪绿淡出，
// 帮助定位「哪块区域在持续重绘」。仅 GX_INSPECT=1 时有效，其余为空操作。
func (w *Window) SetRepaintFlash(on bool) bool {
	handle, ok := w.leaseOpened()
	if !ok {
		return false
	}
	defer w.releaseLease()
	return cRepaintFlash(handle, on) == 0
}

// RequestClose 请求 Rust 事件循环退出（线程安全、非阻塞）。下一轮 Poll 返回
// Exit → ShouldClose=true，Host 主循环随即 CloseWindow。供后台 goroutine
// （定时自动关窗、外部信号）调用：与 Close 的区别：不等待、不销毁——只请求。
func (w *Window) RequestClose() {
	handle, ok := w.leaseHandle()
	if !ok {
		return
	}
	defer w.releaseLease()
	cWindowClose(handle)
}

// VSyncMode 是 present/vsync 模式（P4.5 VSyncControl，高刷专项）。
type VSyncMode int

const (
	// VSyncFifo 默认：帧节奏由 swapchain 背压对齐屏幕刷新率（144Hz 屏 → 144fps），
	// 不撕裂、不空转烧 CPU。
	VSyncFifo VSyncMode = 0
	// VSyncMailbox 三缓冲替换：低延迟且不撕裂；多数 X11 驱动不支持（SetVSync 报错）。
	VSyncMailbox VSyncMode = 1
	// VSyncImmediate 关 vsync 立即上屏：可能撕裂，240fps 压测 / 极限低延迟专用。
	VSyncImmediate VSyncMode = 2
)

// SetVSync 运行时切换 present 模式（VSyncControl）。窗口已开（渲染器已创建）
// 立即 reconfigure 生效；未开窗则记录请求，首窗 resumed 时应用。
// surface 不支持该模式返回错误（保持原值）——144Hz 目标态常用：
// Fifo 跑满刷新率；压测/低延迟切 Immediate 观察 GPU 上限。
func (w *Window) SetVSync(mode VSyncMode) error {
	if mode < VSyncFifo || mode > VSyncImmediate {
		return fmt.Errorf("rustbackend: 未知的 VSyncMode %d", mode)
	}
	if w.isClosed() {
		return fmt.Errorf("rustbackend: 窗口已关闭")
	}
	handle, ok := w.leaseHandle()
	if !ok {
		// 未开窗：Rust 侧 Backend 已存在（handle 在 Open 才有）——这里只能先拒绝，
		// 开窗后再设置（与 RequestClose 同语义：句柄未就绪不静默）。
		return fmt.Errorf("rustbackend: 窗口未打开（先经 Host.Render/OpenWindow）")
	}
	defer w.releaseLease()
	if rc := cWindowSetVSync(handle, int(mode)); rc != 0 {
		return fmt.Errorf("rustbackend: surface 不支持 VSyncMode %d（rc=%d）", mode, rc)
	}
	return nil
}

// MousePassthroughMode 鼠标穿透模式。
type MousePassthroughMode int

const (
	// PassthroughOff 正常接收鼠标（恢复全窗口输入形状）。
	PassthroughOff MousePassthroughMode = iota
	// PassthroughWhole 整窗级：窗口不接收任何鼠标事件，点击落到下层窗口。
	PassthroughWhole
	// PassthroughRegion 区域级：只有本帧「有内容」的区域（不透明背景/图片/
	// canvas/video/边框 + 可交互命中框）接收鼠标，其余透明区点击落到下层
	// 窗口（与旧 skia glwindow 按 DrawLog 逐帧重设 XShape 同语义）。输入形状
	// 随帧自动更新（内容矩形变更时才调 XShape）。
	PassthroughRegion
)

// SetMousePassthroughMode 设置鼠标穿透模式（区域级为推荐形态）。
//
// 窗口未打开时拒绝（不静默）——与 SetVSync 同语义：句柄未就绪先经
// Host.Render/OpenWindow 开窗再设置。区域级 X11 经 XShape ShapeInput 实现，
// Wayland 与 Windows/macOS 无区域级 API 返回错误（可用整窗级回退）；
// 整窗级三端全覆盖（X11 XShape / Win 扩展样式 / mac ignoresMouseEvents）。
func (w *Window) SetMousePassthroughMode(mode MousePassthroughMode) error {
	if mode < PassthroughOff || mode > PassthroughRegion {
		return fmt.Errorf("rustbackend: 未知的 MousePassthroughMode %d", mode)
	}
	if w.isClosed() {
		return fmt.Errorf("rustbackend: 窗口已关闭")
	}
	handle, ok := w.leaseHandle()
	if !ok {
		return fmt.Errorf("rustbackend: 窗口未打开（先经 Host.Render/OpenWindow）")
	}
	defer w.releaseLease()
	if rc := cWindowSetMousePassthrough(handle, int(mode)); rc != 0 {
		return fmt.Errorf("rustbackend: SetMousePassthroughMode(%d) 失败（rc=%d，平台不支持或系统库缺失）", mode, rc)
	}
	return nil
}

// SetMousePassthrough 整窗级穿透开关（SetMousePassthroughMode 的布尔便利形式）。
func (w *Window) SetMousePassthrough(enabled bool) error {
	if enabled {
		return w.SetMousePassthroughMode(PassthroughWhole)
	}
	return w.SetMousePassthroughMode(PassthroughOff)
}

// VSync 返回当前请求的 vsync 模式（诊断用）。
func (w *Window) VSync() VSyncMode {
	handle, ok := w.leaseHandle()
	if !ok {
		return VSyncFifo
	}
	defer w.releaseLease()
	return VSyncMode(cWindowGetVSync(handle))
}

// Close 实现 app.Window。
//
// 优雅关闭顺序（P4 目标态生命周期）：
//  1. cWindowClose 只发退出请求（Rust 侧设置 shutdown + 唤醒事件循环），不释放内存；
//  2. 若本窗口被泵过，再非阻塞泵几轮让 Rust 观测 Exit、清空渲染器槽
//     （surface/设备与事件循环同生命周期，必须在 destroy 前释放）；
//  3. cWindowDestroy 释放调用方持有的强引用（Rust 侧兜底清空 app/el/renderer）；
//  4. 从全局注册表注销并清理回调上下文（评审 P1 泄漏）。
func (w *Window) Close() error {
	// P0 UAF 修复：先取租约写锁，等待所有在途 cgo 操作（Poll/Draw/平台控制）
	// 完成。之后 closed=true 立即使新的 leaseHandle() 失败，且 destroy 在写锁
	// 独占区内执行——不可能再有线程持有该 handle。
	w.leaseMu.Lock()
	w.mu.Lock()
	if w.closed {
		w.mu.Unlock()
		w.leaseMu.Unlock()
		return nil
	}
	w.closed = true
	handle := w.handle
	w.handle = nil
	pumped := w.pumped
	key := w.regKey
	w.mu.Unlock()

	if handle != nil {
		if w.closeBackendFn != nil {
			// 测试注入：观测 destroy 时机，不触碰真实 Rust 句柄。
			w.closeBackendFn(handle, pumped)
			w.destroyed = true
		} else {
			// 1. 请求 Rust 事件循环退出（不释放内存）。
			cWindowClose(handle)
			// 2. 泵过的窗口：非阻塞泵到退出（通常 1-2 轮），让渲染器槽先释放。
			if pumped {
				for i := 0; i < 8; i++ {
					if cWindowPoll(handle) != 1 {
						break
					}
				}
			}
			// 3. 释放 Backend（若未泵过，没有 GPU 资源，Rust destroy 兜底清理）。
			if !w.destroyed {
				cWindowDestroy(handle)
				w.destroyed = true
			}
		}
	}
	w.leaseMu.Unlock()

	// 4. 注销全局注册表 + 清理 Rust 侧回调上下文（评审 P1 泄漏）。
	if key != 0 {
		windowsMu.Lock()
		delete(windows, key)
		windowsMu.Unlock()
	}
	return nil
}

// Config 实现 app.Window。
func (w *Window) Config() app.WindowConfig { return w.cfg }

// Version 返回 Rust 后端版本（探测用）。
func Version() string { return cVersion() }
