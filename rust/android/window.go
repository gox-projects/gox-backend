//go:build android

package androidbackend

// Window 是 Android 平台的 gxapp.Window / FramePresenter 实现，承接与桌面
// rustbackend.Window 对等的职责：持有场景树、产出帧、管理 surface 与渲染内核。
//
// 平台差异只在事件源：桌面窗口由 Host 主循环 Poll 驱动；Android 的生命周期 /
// size / paint / touch / IME 由 Kotlin 薄宿主（GameActivity + SurfaceView）经
// JNI 转发。因此本类型把这些事件以公开方法暴露（OnSurfaceReady / OnSurfaceLost /
// OnSize / OnPaint / OnTouch / OnTextInput），由装配层转发。装配后与桌面同构：
//
//	handle := gxapp.Use(androidbackend.NewBackend())
//	app, _ := handle.Render(func() any { return ui.Playground() }, cfg)
//	win := handle.WindowOf(app).(*androidbackend.Window)
//	app.SetFrameClock(win.FrameClock())
//
// 编辑器专属的点击/滚动语义不进本包：OnTouch 只做坐标换算与手势阈值判定，
// 命中框经 TouchSink 回调交给上层业务（见 TouchSink）。

import (
	"encoding/json"
	"fmt"
	"log"
	"strconv"
	"strings"
	"sync"
	"unsafe"

	rustbackend "github.com/gox-projects/gox-backend/rust/go"
	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/scheduler"
)

var (
	_ gxapp.Window         = (*Window)(nil)
	_ gxapp.FramePresenter = (*Window)(nil)
	_ gxapp.HostedWindow   = (*Window)(nil)
	_ scheduler.FrameClock = (*PaintClock)(nil)
)

// TouchSink 是触摸语义回调：本包完成坐标换算（物理→逻辑）与手势阈值判定后，
// 把 tap / drag 交给上层。上层用 Window.Hits() / Window.Root() 自行命中。
type TouchSink interface {
	OnTap(w *Window, px, py float32)
	OnDrag(w *Window, px, py, dy float32) bool // 返回 true 表示已消费（如编辑器滚动）
}

// TouchAction 是 Kotlin 宿主传入的触摸动作，语义对齐 Android MotionEvent，
// 与已移除的 x/mobile touch.Type 一一对应（Begin↔ACTION_DOWN 等）。
type TouchAction int

const (
	TouchBegin   TouchAction = 0 // ACTION_DOWN
	TouchMove    TouchAction = 1 // ACTION_MOVE
	TouchEnd     TouchAction = 2 // ACTION_UP
	TouchCancel  TouchAction = 3 // ACTION_CANCEL
)

// TouchEvent 是平台无关的触摸事件（Kotlin onTouchEvent 经 JNI 转成此结构）。
// X/Y 为物理像素，由 OnTouch 统一换算成逻辑坐标后再交给 TouchSink。
type TouchEvent struct {
	Action    TouchAction
	X, Y      float32 // 物理像素
	PointerID int
}

// TextInputEvent 是系统 IME 文本事件（对齐 TouchSink 的 sink 模式）。
// Kind 取值见 TextInput* 常量；Text 为 commitText 的内容或按键名。
type TextInputEvent struct {
	Kind  TextInputKind
	Text  string
	Arg1  int // deleteSurroundingText(before) / keyCode
	Arg2  int // deleteSurroundingText(after)
}

type TextInputKind int

const (
	TextCommit        TextInputKind = 0 // 提交文本（commitText）
	TextDeleteAround  TextInputKind = 1 // 删除光标前后字符
	TextKey           TextInputKind = 2 // 按键（回车/退格/方向键等）
)

// TextInputSink 是 IME 文本回调：Kotlin InputConnection 收到的文本/按键经
// JNI 转成 TextInputEvent，本包透传给上层业务（编辑器 Insert/Backspace 等）。
// 与 TouchSink 同构——本包只做事件 plumbing，不碰编辑器业务。
type TextInputSink interface {
	OnTextInput(w *Window, e TextInputEvent)
}

// wakePaint 由装配层注入（JNI upcall 请求 Kotlin Choreographer.postFrameCallback）。
// Draw/Present 标脏后唤醒帧循环：Kotlin 收到 upcall 后在下一 vsync 调 onPaintTick。
type wakeFunc func()

type Window struct {
	mu      sync.Mutex
	cfg     gxapp.WindowConfig
	root    *gxscene.Node
	dirty   bool
	painted bool
	opened  bool

	physW  int
	physH  int
	dpr    float32

	// hits 来自 V2 渲染内核同源布局盒（gx_android_frame_meta），不再依赖 Skia
	// 整树 CPU 光栅化。跨帧持有一份快照供触摸命中/滚动/编辑器定位/E2E 使用。
	hits []gxscene.HitBox

	touchGate TouchGate // 手势判定（tap vs drag），逻辑见 touch_gate.go

	// 触摸链路诊断计数：判断交互失效卡在哪一层（Kotlin→JNI→OnTouch→sink→hits）。
	// down/move/up 为原始事件数；tap/drag 为 TouchGate 判定后真正回调 sink 的次数。
	touchDown uint64
	touchMove uint64
	touchUp   uint64
	touchTap  uint64
	touchDrag uint64

	// nativeWindow 由 Kotlin 经 JNI 直传并缓存，surface 重建时换新指针。
	// 生命周期由 Kotlin 宿主拥有：surfaceDestroyed 必须先 OnSurfaceLost 再释放。
	nativeWindow unsafe.Pointer
	visible      bool

	clock    *PaintClock
	wake     wakeFunc
	sink     TouchSink
	textSink TextInputSink
	closed   bool
}

// NewWindow 创建窗口实例（时钟在首次 GetFrameClock 时惰性注入 send 回调）。
func NewWindow() *Window {
	return &Window{clock: NewPaintClock(nil)}
}

// ---- gxapp.Window 契约 ----

func (w *Window) Open(cfg gxapp.WindowConfig) error {
	if cfg.Width <= 0 {
		cfg.Width = 1080
	}
	if cfg.Height <= 0 {
		cfg.Height = 720
	}
	w.mu.Lock()
	w.cfg = cfg
	w.opened = true
	w.mu.Unlock()
	return nil
}

func (w *Window) Config() gxapp.WindowConfig {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.cfg
}

func (w *Window) Draw(root *gxscene.Node) error {
	w.mu.Lock()
	prev := w.dirty
	w.root = root
	w.dirty = true
	w.wakeIfDirtyLocked(prev)
	w.mu.Unlock()
	return nil
}

// Run 是 no-op：Android 事件循环由 app.Main 驱动，不阻塞在 Window 内。
func (w *Window) Run() error { return nil }

// Poll 实现 gxapp.HostedWindow（P4 目标态硬约束）：Android 的事件源是
// x/mobile 的 app.Main（生命周期/size/paint/touch 经 On* 方法转发），装配层
// 不跑 Host.Run，而在每个 paint 周期手动 DrainTurn（见 main.go）。因此这里
// 与 Web 后端同语义——无可轮询事件，no-op；存在仅为满足开窗契约。
func (w *Window) Poll() error { return nil }

// ShouldClose 实现 gxapp.HostedWindow：Android 关闭走 app.Main 生命周期，
// 不由 Host 主循环查询；窗口 Close 后返回 true，恒不主动触发关闭。
func (w *Window) ShouldClose() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.closed
}

func (w *Window) Close() error {
	w.mu.Lock()
	w.opened = false
	w.closed = true
	w.mu.Unlock()
	v2Destroy()
	return nil
}

// Present 实现 gxapp.FramePresenter：与桌面同语义的帧级短路。
func (w *Window) Present(frame *gxapp.Frame) error {
	if frame == nil {
		return w.Draw(nil)
	}
	w.mu.Lock()
	prev := w.dirty
	w.root = frame.Root
	if !w.painted || frame.FullSync || len(frame.Changes) > 0 {
		if frame.FullSync {
			w.hits = nil
		}
		w.dirty = true
		w.wakeIfDirtyLocked(prev)
	}
	w.mu.Unlock()
	return nil
}

func (w *Window) wakeIfDirtyLocked(prev bool) {
	if !prev && w.dirty && w.wake != nil {
		w.wake()
	}
}

// ---- 装配层注入点 ----

// SetWakePaint 注入 paint 事件发送函数（a.Send(paint.Event{})）。
func (w *Window) SetWakePaint(fn func()) {
	w.mu.Lock()
	w.wake = fn
	w.mu.Unlock()
	w.clock.SetSend(fn)
}

// FrameClock 返回统一帧时钟，装配层传给 app.SetFrameClock。
func (w *Window) FrameClock() scheduler.FrameClock { return w.clock }

// Clock 返回具体时钟类型（供装配层 Pending 诊断）。
func (w *Window) Clock() *PaintClock { return w.clock }

// SetTouchSink 注入触摸语义回调（编辑器定位/滚动/点击冒泡由上层实现）。
func (w *Window) SetTouchSink(s TouchSink) {
	w.mu.Lock()
	w.sink = s
	w.mu.Unlock()
}

// SetTextInputSink 注入 IME 文本回调（编辑器输入由上层实现）。
func (w *Window) SetTextInputSink(s TextInputSink) {
	w.mu.Lock()
	w.textSink = s
	w.mu.Unlock()
}

// ---- 平台事件注入（由 Kotlin 宿主经 JNI 转发）----

// OnSurfaceReady 在 SurfaceView.surfaceCreated 调用：Kotlin 从 Surface 取得
// ANativeWindow* 并经 JNI 直传。V2 渲染器在此立即构造（直通 ANativeWindow），
// 不再走 x/mobile 的 GLES context，也没有 gomobile 抢占窗口的问题。
func (w *Window) OnSurfaceReady(nativeWindow unsafe.Pointer) error {
	v2ResetForNewSurface() // surface 重建：给 V2 一次全新机会
	w.mu.Lock()
	w.nativeWindow = nativeWindow
	w.visible = true
	w.mu.Unlock()
	// 首帧渲染所需的 hits 由 V2 渲染后从 frameMeta 导出；尺寸未到时由 OnSize 补触发。
	if nativeWindow == nil {
		return fmt.Errorf("OnSurfaceReady: Kotlin 传入的 ANativeWindow 为空")
	}
	return nil
}

// OnSurfaceLost 在 SurfaceView.surfaceDestroyed 调用：必须先销毁 V2（释放
// wgpu/GPU 资源与旧 surface 占用），返回后 Kotlin 才释放 ANativeWindow 引用。
func (w *Window) OnSurfaceLost() {
	w.mu.Lock()
	w.visible = false
	w.painted = false
	w.nativeWindow = nil
	w.hits = nil
	w.mu.Unlock()
	v2Destroy()
}

// OnSize 在 size.Event 到达时调用：记录物理像素与 DPR，重建画布。
func (w *Window) OnSize(physW, physH int, dpr float32) {
	if physW <= 0 || physH <= 0 {
		return
	}
	if dpr <= 0 {
		dpr = 1
	}
	w.mu.Lock()
	w.physW, w.physH, w.dpr = physW, physH, dpr
	w.mu.Unlock()
	if v2Ready() {
		// 与 v2New 一致：surface 分辨率用物理像素；dpr 透传给渲染内核做 hiDPI。
		v2Resize(physW, physH, dpr)
	}
}

// OnPaint 由 Kotlin Choreographer 帧回调（onPaintTick）经 JNI 调用：先派发
// 帧时钟（Scheduler dirty 门控），再走 V2 直通渲染。迁移后无 GLES 回退，
// V2 不可用直接给出明确错误（诊断串/RenderPath），不再静默降级到模糊回退。
// 返回 true 表示本帧确实绘制了（供装配层统计，Kotlin 无需 a.Publish）。
func (w *Window) OnPaint() bool {
	w.clock.emit()
	w.mu.Lock()
	defer w.mu.Unlock()
	if !w.opened || !w.visible || w.root == nil || !w.dirty {
		return false
	}

	// V2 渲染器懒初始化：ANativeWindow 已由 OnSurfaceReady 直传并缓存。
	// v2Disabled 为真时不重试——本机已判定 V2 present 不可用。
	if !v2Ready() && !v2Disabled() {
		if w.nativeWindow == nil {
			v2r.lastErr = "OnSurfaceReady 尚未收到 Kotlin 传入的 ANativeWindow"
			log.Printf("[androidbackend] %s", v2r.lastErr)
			return false
		}
		// 传物理像素尺寸：内核按该尺寸同时做布局与 surface 配置。
		log.Printf("[androidbackend] V2 初始化: surface %dx%d (dpr=%.2f)", w.physW, w.physH, w.dpr)
		if err := v2New(w.nativeWindow, w.physW, w.physH, w.dpr); err != nil {
			log.Printf("[androidbackend] V2 初始化失败（无 GLES 回退）: %v", err)
		}
	}
	if !v2Ready() {
		// 无回退路径：把失败原因暴露给诊断弹窗，而不是静默黑屏。
		if v2r.lastErr == "" {
			v2r.lastErr = "V2 未就绪且无 GLES 回退（本机 GPU present 不可用）"
		}
		return false
	}
	w.paintV2Locked()
	return true
}

// paintV2Locked 是 Rust 渲染内核路径：GRX3 序列化 → apply/render → 从 V2 同源
// display 布局盒导出命中框与实测尺寸。不再用 Skia 整树 CPU 光栅化。
// 帧与 surface 用逻辑尺寸（系统拉伸到物理视口）。
func (w *Window) paintV2Locked() {
	lw, lh := w.logicalSizeLocked()
	data, err := rustbackend.SerializeFrameBinV3(w.root, uint32(lw), uint32(lh))
	if err != nil {
		log.Printf("[androidbackend] V2 序列化失败: %v", err)
		return
	}
	if err := v2Apply(data); err != nil {
		log.Printf("[androidbackend] V2 apply 失败: %v", err)
	}
	if err := v2Render(); err != nil {
		log.Printf("[androidbackend] V2 render 失败: %v", err)
		return
	}
	// 渲染成功后，命中框与实测尺寸取自同一份 display 快照——与屏幕像素同源。
	w.refreshHitsAndMeasured()

	w.painted = true
	w.dirty = hasActiveAnimation(w.root)
}

// frameMetaJSON 是 gx_android_frame_meta 的 Go 侧解码结构。
// hits 每项：[x,y,w,h,nid,clipX,clipY,clipW,clipH,hasClip,cursor]
// measured 每项：[nid,w,h]
type frameMetaJSON struct {
	Hits     [][]json.RawMessage `json:"hits"`
	Measured [][]json.RawMessage `json:"measured"`
}

// refreshHitsAndMeasured 从 V2 渲染导出重建命中框，并回流实测尺寸到 core。
// 命中框坐标已在 Rust 侧按逻辑坐标产出的 display 盒（与 GRX3 布局同一份），
// 与旧 Skia 路径口径一致，因此触摸层的坐标换算与 Contains 逻辑保持零改动。
func (w *Window) refreshHitsAndMeasured() {
	raw := frameMeta()
	if raw == "" {
		return
	}
	var m frameMetaJSON
	if err := json.Unmarshal([]byte(raw), &m); err != nil {
		log.Printf("[androidbackend] frameMeta 解析失败: %v", err)
		return
	}

	// 先回流实测尺寸（虚拟列表/自动高度依赖）。
	if len(m.Measured) > 0 {
		ms := make([]gxscene.Measured, 0, len(m.Measured))
		for _, row := range m.Measured {
			if len(row) < 3 {
				continue
			}
			var idStr string
			var wv, hv float64
			if json.Unmarshal(row[0], &idStr) != nil ||
				json.Unmarshal(row[1], &wv) != nil ||
				json.Unmarshal(row[2], &hv) != nil {
				continue
			}
			ms = append(ms, gxscene.Measured{ID: gxscene.ParseNodeID(idStr), W: wv, H: hv})
		}
		if len(ms) > 0 {
			gxscene.PublishMeasured(ms)
		}
	}

	if len(m.Hits) == 0 {
		return
	}
	// nid → *Node 映射：遍历场景树一次，命中框直接引用宿主节点指针，
	// 上层 DispatchBubble 与旧 Skia 路径完全同构。
	byID := make(map[gxscene.NodeID]*gxscene.Node)
	var walk func(*gxscene.Node)
	walk = func(n *gxscene.Node) {
		if n == nil {
			return
		}
		byID[n.ID] = n
		for _, c := range n.Children {
			walk(c)
		}
	}
	walk(w.root)

	// 注意：本函数在 paintV2Locked → OnPaint 的 w.mu 临界区内调用，
	// 调用方已持锁，此处直接写 w.hits，不再加锁（避免重入死锁）。
	hits := make([]gxscene.HitBox, 0, len(m.Hits))
	for _, row := range m.Hits {
		if len(row) < 11 {
			continue
		}
		var x, y, bw, bh, cx, cy, cw, ch float32
		if json.Unmarshal(row[0], &x) != nil || json.Unmarshal(row[1], &y) != nil ||
			json.Unmarshal(row[2], &bw) != nil || json.Unmarshal(row[3], &bh) != nil ||
			json.Unmarshal(row[5], &cx) != nil || json.Unmarshal(row[6], &cy) != nil ||
			json.Unmarshal(row[7], &cw) != nil || json.Unmarshal(row[8], &ch) != nil {
			continue
		}
		var nidStr, cursor string
		var hasClip bool
		_ = json.Unmarshal(row[4], &nidStr)
		_ = json.Unmarshal(row[9], &hasClip)
		_ = json.Unmarshal(row[10], &cursor)
		hits = append(hits, gxscene.HitBox{
			Node:    byID[gxscene.ParseNodeID(nidStr)],
			X: x, Y: y, W: bw, H: bh,
			ClipX: cx, ClipY: cy, ClipW: cw, ClipH: ch, HasClip: hasClip,
			Cursor: cursor,
		})
	}
	w.hits = hits
}

// dprAllowsSubpixel 判断 dpr 是否适合 LCD subpixel 渲染（整数倍为 true）。
// 仅用于诊断串展示，内联自旧 skia 包的同款纯函数。
func dprAllowsSubpixel(dpr float32) bool {
	if dpr <= 0 {
		return false
	}
	const eps = 1e-3
	diff := dpr - float32(int(dpr))
	if diff < 0 {
		diff = -diff
	}
	return diff < eps
}

// hasActiveAnimation 报告树中是否存在活跃动画（blink 等），供帧循环维持重绘。
// 纯 Go 遍历，语义与 Skia/Rust/Web 端 AnimationFromProps 对齐。
func hasActiveAnimation(root *gxscene.Node) bool {
	if root == nil {
		return false
	}
	found := false
	var visit func(*gxscene.Node)
	visit = func(n *gxscene.Node) {
		if n == nil || found {
			return
		}
		if _, ok := gxscene.AnimationFromProps(n.Props); ok {
			found = true
			return
		}
		for _, c := range n.Children {
			visit(c)
		}
	}
	visit(root)
	return found
}

// HasPendingPaint 报告是否有未消费的绘制请求（装配层用于续帧兜底）。
func (w *Window) HasPendingPaint() bool {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.dirty
}

// OnTouch 把 Kotlin 传入的触摸事件（物理像素）换算为逻辑坐标，做手势阈值
// 判定后回调 TouchSink。坐标契约：MotionEvent 是物理像素，hitbox/编辑器命中是逻辑坐标。
func (w *Window) OnTouch(e TouchEvent) {
	w.mu.Lock()
	dpr := w.dpr
	sink := w.sink
	switch e.Action {
	case TouchBegin:
		w.touchDown++
		w.touchGate.Reset(e.Y)
	case TouchMove:
		w.touchMove++
	case TouchEnd, TouchCancel:
		w.touchUp++
	}
	w.mu.Unlock()
	if dpr <= 0 {
		dpr = 1
	}
	e.X, e.Y = e.X/dpr, e.Y/dpr
	switch e.Action {
	case TouchBegin:
		// Reset 已在上面持锁完成
	case TouchMove:
		w.mu.Lock()
		dragging, dy := w.touchGate.Move(e.Y)
		if dragging {
			w.touchDrag++
		}
		w.mu.Unlock()
		if dragging && sink != nil {
			sink.OnDrag(w, e.X, e.Y, dy)
		}
	case TouchEnd, TouchCancel:
		w.mu.Lock()
		isTap := w.touchGate.End(e.Y)
		if isTap {
			w.touchTap++
		}
		w.mu.Unlock()
		// TouchGate.End 已保证：本次手势拖动过就不返回 tap（滚动不误触编辑器）。
		if isTap && e.Action == TouchEnd && sink != nil {
			sink.OnTap(w, e.X, e.Y)
		}
	}
}

// OnTextInput 把 Kotlin IME 文本事件透传给上层 TextInputSink。
func (w *Window) OnTextInput(e TextInputEvent) {
	w.mu.Lock()
	sink := w.textSink
	w.mu.Unlock()
	if sink != nil {
		sink.OnTextInput(w, e)
	}
}

// ---- 供 TouchSink / 装配层查询 ----

// Hits 返回最近一帧命中框快照（逻辑坐标）。
func (w *Window) Hits() []gxscene.HitBox {
	w.mu.Lock()
	defer w.mu.Unlock()
	return append([]gxscene.HitBox(nil), w.hits...)
}

// Root 返回当前场景树根节点。
func (w *Window) Root() *gxscene.Node {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.root
}

// Dpr / LogicalSize 供坐标换算与视口布局使用。
func (w *Window) Dpr() float32 {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.dpr <= 0 {
		return 1
	}
	return w.dpr
}

// RenderPath 返回当前实际渲染路径的短标识，供真机诊断角标显示。
// 迁移后无 GLES 回退：V2 首个 paint 懒初始化前显示 init，失败禁用后显示 error。
func (w *Window) RenderPath() string {
	if v2Ready() {
		return "v2-wgpu"
	}
	if v2Disabled() {
		return "error-no-gpu"
	}
	return "init"
}

// PhysSize 返回当前物理像素尺寸，供真机诊断角标显示。
func (w *Window) PhysSize() (int, int) {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.physW, w.physH
}

func (w *Window) LogicalSize() (int, int) {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.logicalSizeLocked()
}

// FullDiag 返回完整真机诊断文本：当前渲染路径/DPR/尺寸 + wgpu GPU 探测详情。
// 供 UI"诊断按钮"弹出显示，替代 logcat 抓日志。
func (w *Window) FullDiag() string {
	pw, ph := w.PhysSize()
	lw, lh := w.LogicalSize()
	dpr := w.Dpr()
	var b strings.Builder
	b.WriteString("=== 渲染状态 ===\n")
	b.WriteString(fmt.Sprintf("路径: %s\n", w.RenderPath()))
	b.WriteString(fmt.Sprintf("DPR: %.6f (整数倍=%v)\n", dpr, dprAllowsSubpixel(dpr)))
	b.WriteString(fmt.Sprintf("物理: %dx%d  逻辑: %dx%d\n", pw, ph, lw, lh))
	b.WriteString(fmt.Sprintf("字体LCD(subpixel): %v\n", false))
	b.WriteString(fmt.Sprintf("C ABI 版本: %s\n", Version()))
	// 触摸链路计数：down/move/up 是原生事件，tap/drag 是判定后回调 sink 的次数。
	// 场景：down 有值但 tap=0 → 手势判定吞掉点击；tap>0 但界面不动 → hits/命中问题。
	w.mu.Lock()
	td, tm, tu, tt, tg := w.touchDown, w.touchMove, w.touchUp, w.touchTap, w.touchDrag
	sinkSet := w.sink != nil
	hitN := len(w.hits)
	w.mu.Unlock()
	b.WriteString("\n=== 触摸链路 ===\n")
	b.WriteString(fmt.Sprintf("down=%d move=%d up=%d | tap=%d drag=%d\n", td, tm, tu, tt, tg))
	b.WriteString(fmt.Sprintf("sink已注入=%v hits=%d\n", sinkSet, hitN))
	// V2 懒初始化状态与最后失败原因：路径停在 init 时，从这里看为什么。
	if !v2Ready() && !v2Disabled() && v2r.lastErr != "" {
		b.WriteString(fmt.Sprintf("V2 初始化失败(尝试%d次): %s\n", V2InitTries(), V2LastErr()))
	}
	if v2Disabled() {
		b.WriteString(fmt.Sprintf("V2 已禁用(无 GLES 回退): %s\n", V2LastErr()))
	}
	b.WriteString("\n")
	b.WriteString(Diag())
	return b.String()
}

// CopyToClipboard 把文本写入 Android 系统剪贴板（转发到注入的 Kotlin JNI 桥）。
// 供诊断弹窗"一键复制"按钮经装配层注入调用。
func (w *Window) CopyToClipboard(text string) error { return CopyToClipboard(text) }

func (w *Window) logicalSizeLocked() (int, int) {
	if w.physW <= 0 || w.dpr <= 0 {
		return 1080, 720
	}
	return int(float32(w.physW) / w.dpr), int(float32(w.physH) / w.dpr)
}

// EditorRowAt 命中 (px,py) 下的编辑器可视行，返回真实行号（data-line）与
// 相对行首的 x 偏移。列换算交给业务层（ui.PickColumn）——依赖编辑器字符度量，
// 不进能力包。ok=false 表示不在编辑器行内。
func (w *Window) EditorRowAt(px, py float32) (line int, relX float64, ok bool) {
	return editorRowAt(w.Hits(), px, py)
}

// EditorRowAtHits 是 EditorRowAt 的快照版本（调用方已持有 hits）。
func (w *Window) EditorRowAtHits(hits []gxscene.HitBox, px, py float32) (int, float64, bool) {
	return editorRowAt(hits, px, py)
}

func editorRowAt(hits []gxscene.HitBox, px, py float32) (int, float64, bool) {
	for i := range hits {
		h := hits[i]
		if h.Node == nil || h.Node.Props == nil || h.H <= 0 {
			continue
		}
		if cls, _ := h.Node.Props["class"].(string); !strings.Contains(cls, "gx-editor-row") {
			continue
		}
		if py < h.Y || py >= h.Y+h.H || px < h.X {
			continue
		}
		line := 0
		if s, ok := h.Node.Props["data-line"].(string); ok {
			if n, err := strconv.Atoi(s); err == nil {
				line = n
			}
		}
		return line, float64(px) - (float64(h.X) + 50), true
	}
	return 0, 0, false
}

// DragScrollAt 通用滚动路由：把拖动增量交给 (px,py) 下 overflow:auto/scroll
// 容器的 scroll-top。编辑器走上层 TouchSink，故这里跳过 gx-editor 类容器。
func (w *Window) DragScrollAt(px, py, delta float32) bool {
	w.mu.Lock()
	hits, root := w.hits, w.root
	w.mu.Unlock()
	if root == nil {
		return false
	}
	var target *gxscene.Node
	var box gxscene.HitBox
	for i := range hits {
		h := hits[i]
		if h.Node == nil || !h.Contains(px, py) {
			continue
		}
		for n := h.Node; n != nil; n = n.Parent() {
			ov, _ := n.Props["overflow"].(string)
			ov = strings.ToLower(strings.TrimSpace(ov))
			if ov != "auto" && ov != "scroll" {
				continue
			}
			if cls, _ := n.Props["class"].(string); strings.Contains(cls, "gx-editor") {
				continue
			}
			target, box = n, h
			break
		}
		if target != nil {
			break
		}
	}
	if target == nil {
		return false
	}
	// 关键修复：box 必须是 overflow 容器自身的裁剪后 hitbox，而不是命中节点
	// （如纯文本）的 hitbox。纯文本节点高度=完整内容高度，若拿它当可视高度，
	// maxScroll = 内容高 - 内容高 = 0，表现为"对话框滚不动"。
	// 容器 div 自身也在 hits 里，找到它的盒作为可视窗口高度。
	if hb, ok := hitBoxOf(hits, target); ok {
		box = hb
	}
	w.mu.Lock()
	cur := propFloat(target.Props["scroll-top"])
	maxScroll := w.contentSizeLocked(target, box, hits) - box.H
	// delta=dy=e.Y-start.Y：手指上滑 dy<0，此时应 scroll-top 增大以看到下方内容
	// （与编辑器路径 -dy 同号）。故这里取 -delta。
	next := cur - delta
	if next < 0 {
		next = 0
	}
	if next > maxScroll {
		next = maxScroll
	}
	if next != cur {
		target.Props["scroll-top"] = float64(next)
	}
	w.mu.Unlock()
	return true
}

func (w *Window) contentSizeLocked(container *gxscene.Node, box gxscene.HitBox, hits []gxscene.HitBox) float32 {
	sub := map[*gxscene.Node]bool{}
	var walk func(*gxscene.Node)
	walk = func(n *gxscene.Node) {
		sub[n] = true
		for _, c := range n.Children {
			walk(c)
		}
	}
	walk(container)
	cur := propFloat(container.Props["scroll-top"])
	maxBottom := box.Y + box.H
	for _, h := range hits {
		if h.Node != nil && sub[h.Node] && h.Y+h.H > maxBottom {
			maxBottom = h.Y + h.H
		}
	}
	return maxBottom - box.Y + cur
}

// hitBoxOf 返回节点在本帧的命中盒。overflow 容器 div 自身也会登记 hitbox，
// 其 H 是裁剪后的可视高度（受 max-height 约束），用作滚动窗口高度。
func hitBoxOf(hits []gxscene.HitBox, n *gxscene.Node) (gxscene.HitBox, bool) {
	for _, h := range hits {
		if h.Node == n {
			return h, true
		}
	}
	return gxscene.HitBox{}, false
}

func propFloat(v any) float32 {
	switch x := v.(type) {
	case float64:
		return float32(x)
	case float32:
		return x
	case int:
		return float32(x)
	case string:
		f, _ := strconv.ParseFloat(strings.TrimSpace(x), 32)
		return float32(f)
	}
	return 0
}

// TestElements 导出关键可点元素的逻辑坐标（E2E 测试桥消费）。
func (w *Window) TestElements() string {
	hits := w.Hits()
	var b strings.Builder
	b.WriteString("{")
	first := true
	add := func(k string, h gxscene.HitBox) {
		if !first {
			b.WriteString(",")
		}
		first = false
		b.WriteString(strconv.Quote(k))
		b.WriteString(fmt.Sprintf(":\"%d %d %d %d\"", int(h.X), int(h.Y), int(h.W), int(h.H)))
	}
	for i := range hits {
		h := hits[i]
		if h.Node == nil || h.Node.Props == nil {
			continue
		}
		cls, _ := h.Node.Props["class"].(string)
		switch {
		case strings.Contains(cls, "gx-sample-row"):
			idx, _ := h.Node.Props["data-index"].(string)
			add("sample-"+idx, h)
		case strings.Contains(cls, "gx-vk-key"):
			key, _ := h.Node.Props["data-key"].(string)
			add("key-"+key, h)
		case strings.Contains(cls, "gx-tool-btn"):
			act, _ := h.Node.Props["data-action"].(string)
			add("tool-"+act, h)
		}
	}
	b.WriteString("}")
	return b.String()
}
