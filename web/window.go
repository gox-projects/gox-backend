package web

import (
	"fmt"
	"sort"
	"strconv"
	"strings"
	"sync"
	"unicode/utf8"

	app "github.com/robertpanvip/gox-core/runtime/app"
	gxaudio "github.com/robertpanvip/gox-core/runtime/audio"
	gxdownload "github.com/robertpanvip/gox-core/runtime/download"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	gxvideo "github.com/robertpanvip/gox-core/runtime/video"
)

// Window 是 Web 后端窗口，实现 app.Window + app.FramePresenter，以及可选的
// Focuser / Measurer / ComputedStyler。所有方法并发安全。
//
// 它持有一棵「镜像」：NodeID → ElemID，以及每条 DOM 元素上写入过的属性/handler，
// 用于增量重绘时只下传真正变化的字段（与 skia 的 framecache 同思路）。
type Window struct {
	mu      sync.Mutex
	driver  Driver
	cfg     app.WindowConfig
	opened  bool
	closed  bool
	frames  uint64
	version uint64

	// 镜像：场景 NodeID → DOM 元素；DOM 元素 → 场景节点信息。
	nodes map[scene.NodeID]*mirrorNode
	elems map[ElemID]*mirrorNode
	root  ElemID

	// sceneRoot 保存最近一帧的场景树根，供全局事件（onResize/onScroll）遍历派发。
	sceneRoot *scene.Node

	// 帧诊断（E2E 用）：最近一次 Present 的增量长度 / 全量标志 / 应用条数。
	lastChangesLen int
	lastFullSync   bool
	lastApplied    int
	// lastChangeSample：最近一帧前 5 条 Change 的摘要（Kind/NodeID/Key），
	// 以及镜像未命中（m==nil 被跳过）的条数。
	lastChangeSample []string
	lastSkipped      int
	lastKinds        map[string]any
}

// ProbeFrame 返回最近一次 Present 的帧诊断信息。
// 注意：js.ValueOf 只接受 []any 不接受 []string、不接受 uint64——字段须用这些类型。
func (w *Window) ProbeFrame() map[string]any {
	w.mu.Lock()
	defer w.mu.Unlock()
	sample := make([]any, 0, len(w.lastChangeSample))
	for _, s := range w.lastChangeSample {
		sample = append(sample, s)
	}
	return map[string]any{
		"lastChangesLen": w.lastChangesLen,
		"lastFullSync":   w.lastFullSync,
		"lastApplied":    w.lastApplied,
		"frames":         int64(w.frames),
		"mirrorNodes":    len(w.nodes),
		"sample":         sample,
		"skipped":        w.lastSkipped,
		"kinds":          w.lastKinds,
	}
}

// mirrorNode 记录一个场景节点在 DOM 侧的镜像状态。
type mirrorNode struct {
	id             scene.NodeID
	elem           ElemID
	kind           string
	text           string
	node           *scene.Node               // 最新场景节点指针（结构变化后刷新，供事件回投）
	firstElem      ElemID                      // 透明节点(#frag)第一个真实 DOM 子元素；作为 before 锚点时用
	attrs          map[string]string           // 最近一次下传的普通属性/样式（含空串=已移除）
	canvasV2       bool                        // 该 canvas 走 v2 位图命令流（命令式 getContext）；true 时忽略 v1 ops
	richHTML       string                      // 最近一次下传的富文本 HTML（rich-text 属性）
	selection      scene.SelectionStyle      // 最近一次下传的 &::selection 子表（富文本选区配色）
	selectionRange scene.SelectionRange      // 最近一次下传的 selection-range（rune 区间）
	handlers       map[string]func(FiredEvent) // 已注册的事件监听（key=规范化事件名）
}

// richHTML 序列化富文本：按 selection-range 给落在 [start,end) rune 区间的分段
// 打上 Selected，再用 &::selection 配色序列化。这样键盘程序化选区与鼠标拖选
// （原生 ::selection）在 Web 端都呈现统一的主题选区色。
func richHTML(rt scene.RichText, sel scene.SelectionStyle, selRange scene.SelectionRange) string {
	if !selRange.Valid() {
		return rt.HTMLWithSelection(sel)
	}
	marked := make(scene.RichText, 0, len(rt))
	pos := 0
	for _, span := range rt {
		n := utf8.RuneCountInString(span.Text)
		if n == 0 {
			continue
		}
		span.Selected = span.Selected || (pos < selRange.End && pos+n > selRange.Start)
		marked = append(marked, span)
		pos += n
	}
	return marked.HTMLWithSelection(sel)
}

func newMirrorNode(id scene.NodeID, elem ElemID, kind string) *mirrorNode {
	return &mirrorNode{
		id: id, elem: elem, kind: kind,
		attrs: map[string]string{}, handlers: map[string]func(FiredEvent){},
	}
}

// Open 构造 Web 后端窗口。selector 指定挂载点（如 "#root"），空串用 document.body。
//
//	win, _ := web.Open("#root")
//	app, _ := app.OpenWith(app.WindowConfig{Backend: "web"}, win)
func Open(selector string) (*Window, error) {
	w := &Window{
		driver: newPlatformDriver(selector),
		nodes:  map[scene.NodeID]*mirrorNode{},
		elems:  map[ElemID]*mirrorNode{},
	}
	return w, nil
}

// MustOpen 同 Open，失败时 panic（适合初始化期确定性装配）。
func MustOpen(selector string) *Window {
	w, err := Open(selector)
	if err != nil {
		panic(err)
	}
	return w
}

// NewWithDriver 用自定义驱动构造窗口——主要给单测注入 memDriver，也给宿主
// 自定义 DOM 实现（如 SSR / 虚拟 DOM）留出扩展点。
func NewWithDriver(d Driver) *Window {
	return &Window{
		driver: d,
		nodes:  map[scene.NodeID]*mirrorNode{},
		elems:  map[ElemID]*mirrorNode{},
	}
}

// Register 把 "web" 后端注册到 app 注册表，装配层随后可用
// app.OpenBackend(app.WindowConfig{Backend:"web"})。selector 同 Open。
func Register(selector string) {
	app.MustRegister("web", func(cfg app.WindowConfig) (app.Window, error) {
		return Open(selector)
	})
}

// ---- app.Window ----

func (w *Window) Open(cfg app.WindowConfig) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.closed {
		return errClosed
	}
	w.cfg = cfg
	w.cfg.Backend = "web"
	w.opened = true
	// 根元素：透明容器，挂到宿主 selector 节点下；场景树的顶层节点插进来。
	if w.root == 0 {
		w.root = w.driver.Create("#root", scene.NoNode)
		w.driver.Mount(w.root)
	}
	// 全局事件：window resize、document scroll 以及文档生命周期事件统一回投到
	// 场景树中注册了对应 handler 的节点，与 Skia/Rust 的全局派发语义一致。
	// 这些事件不在具体元素上触发，挂在 window/document 上由 driver 注册。
	globalEvents := []struct {
		domName  string
		gxNative string
	}{
		{"resize", "onResize"},
		{"scroll", "onScroll"},
		{"load", "onLoad"},
		{"unload", "onUnload"},
		{"beforeunload", "onBeforeUnload"},
		{"visibilitychange", "onVisibilityChange"},
		{"pageshow", "onPageShow"},
		{"pagehide", "onPageHide"},
		{"error", "onError"},
	}
	for _, ge := range globalEvents {
		name, native := ge.domName, ge.gxNative
		w.driver.ListenGlobal(name, func(f FiredEvent) { w.FireGlobalEvent(native, f) })
	}
	return nil
}

// Draw 老式全量绘制路径：按 Root 重建整棵 DOM 镜像。FramePresenter 后端优先走
// Present，Draw 仅在不实现 Present 的场景被调用；这里仍实现以保证接口完整。
func (w *Window) Draw(root *scene.Node) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	if !w.opened {
		return errNotOpen
	}
	if w.closed {
		return errClosed
	}
	w.sceneRoot = root
	w.rebuildLocked(root)
	w.frames++
	w.version++
	return nil
}

// Run 立即返回：Web 后端没有自己的事件循环，事件由浏览器 DOM 驱动、经
// FireEvent 回投到场景树。HostedWindow 路径下不再被调用。
func (w *Window) Run() error { return nil }

// Poll 实现 app.HostedWindow：浏览器是唯一事件源（DOM 事件经 FireEvent 回投、
// 帧重绘经 UIExecutor/浏览器 rAF 驱动），Host 主循环侧无可轮询事件，no-op。
func (w *Window) Poll() error { return nil }

// ShouldClose 实现 app.HostedWindow：Web 窗口不请求关闭（一 tab 一文档，
// 生命周期归浏览器），恒为 false。
func (w *Window) ShouldClose() bool { return false }

// 编译期断言：Web 窗口参与 Host 轮询主循环。
var _ app.HostedWindow = (*Window)(nil)

func (w *Window) Close() error {
	w.mu.Lock()
	defer w.mu.Unlock()
	if w.closed {
		return nil
	}
	w.closed = true
	w.nodes = map[scene.NodeID]*mirrorNode{}
	w.elems = map[ElemID]*mirrorNode{}
	w.root = 0
	return nil
}

func (w *Window) Config() app.WindowConfig {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.cfg
}

// Frames 返回已绘制帧数（观测面）。
func (w *Window) Frames() uint64 {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.frames
}

// Version 返回最近一次帧版本（观测面）。
func (w *Window) Version() uint64 {
	w.mu.Lock()
	defer w.mu.Unlock()
	return w.version
}

// ---- app.FramePresenter ----

// Present 实现增量/全量统一提交。FullSync=true 或首帧时按 Root 全量重建；
// 否则按 Changes 逐条打补丁。返回前 DOM 已同步完成（同步消费契约）。
func (w *Window) Present(frame *app.Frame) error {
	w.mu.Lock()
	defer w.mu.Unlock()
	if !w.opened {
		return errNotOpen
	}
	if w.closed {
		return errClosed
	}
	if frame == nil {
		return fmt.Errorf("web: frame 为 nil")
	}
	w.sceneRoot = frame.Root
	if frame.FullSync || len(w.nodes) == 0 {
		w.rebuildLocked(frame.Root)
		w.lastChangesLen = len(frame.Changes)
		w.lastFullSync = true
		w.lastApplied = len(w.nodes)
		w.lastChangeSample = nil
		w.lastKinds = map[string]any{}
		w.lastSkipped = 0
	} else {
		w.lastChangesLen = len(frame.Changes)
		w.lastFullSync = false
		w.lastSkipped = 0
		w.lastChangeSample = make([]string, 0, 5)
		kinds := map[string]any{}
		counts := map[string]int{}
		for i, c := range frame.Changes {
			counts[c.Kind.String()]++
			if i < 40 {
				w.lastChangeSample = append(w.lastChangeSample,
					fmt.Sprintf("%s id=%s key=%s hit=%v", c.Kind, c.NodeID, c.Key, w.nodes[scene.ParseNodeID(c.NodeID)] != nil))
			}
			if w.nodes[scene.ParseNodeID(c.NodeID)] == nil {
				w.lastSkipped++
			}
		}
		for k, v := range counts {
			kinds[k] = int64(v)
		}
		w.lastKinds = kinds
		w.applyChangesLocked(frame.Changes, frame.Root)
	}
	w.frames++
	w.version = frame.Version
	return nil
}

// ---- 可选能力（app.Focuser / Measurer / ComputedStyler） ----

func (w *Window) Focus(id scene.NodeID) {
	w.mu.Lock()
	e := w.nodes[id]
	w.mu.Unlock()
	if e != nil {
		w.driver.Focus(e.elem)
	}
}

func (w *Window) Measure(id scene.NodeID) (float32, float32, bool) {
	w.mu.Lock()
	e := w.nodes[id]
	w.mu.Unlock()
	if e == nil {
		return 0, 0, false
	}
	x, y, width, height, ok := w.driver.Rect(e.elem)
	_ = x
	_ = y
	return width, height, ok
}

func (w *Window) ComputedStyle(id scene.NodeID, state string) map[string]string {
	w.mu.Lock()
	e := w.nodes[id]
	w.mu.Unlock()
	if e == nil {
		return map[string]string{}
	}
	return w.driver.ComputedStyle(e.elem, state)
}

// VideoState 实现 app.VideoStater：video 节点 ref 的实时状态读取入口。
// 读真实 HTMLVideoElement（js）或镜像（mem）的播放状态，供 ref VideoHandle 用。
func (w *Window) VideoState(id scene.NodeID) (scene.VideoState, bool) {
	w.mu.Lock()
	m := w.nodes[id]
	w.mu.Unlock()
	if m == nil || !strings.EqualFold(m.kind, gxvideo.Kind) {
		return scene.VideoState{}, false
	}
	d, ok := w.driver.VideoState(m.elem)
	if !ok {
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

// AudioState 实现 app.AudioStater：audio 节点 ref 的实时状态读取入口。
// 读真实 HTMLAudioElement（js）或镜像（mem）的播放状态，供 ref AudioHandle 用。
func (w *Window) AudioState(id scene.NodeID) (scene.AudioState, bool) {
	w.mu.Lock()
	m := w.nodes[id]
	w.mu.Unlock()
	if m == nil || !strings.EqualFold(m.kind, gxaudio.Kind) {
		return scene.AudioState{}, false
	}
	d, ok := w.driver.AudioState(m.elem)
	if !ok {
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

// NewDownloadSink 实现 app.DownloadSinkProvider（可选落盘能力）。
// 返回一个全新的 Web 落盘 sink：js 版用 StreamSaver 把字节流写进浏览器下载器，
// native 版为可断言的内存镜像。下载引擎通过 DownloadManager.SetSinkProvider(win)
// 接管此方法，从而复写默认的文件落盘——绕开 wasm 无法 os.OpenFile 的限制。
func (w *Window) NewDownloadSink() gxdownload.Sink {
	return newStreamSink()
}

// NewDownloadManager 返回一个已接管本窗口落盘能力的下载管理器——Web 端
// 「开箱即用」入口：宿主拿它 Configure + Control 即可，落盘自动走 StreamSaver。
// dispatch 可为 nil（事件不回投）。
func (w *Window) NewDownloadManager(dispatch func(scene.NodeID, string, map[string]any)) *app.DownloadManager {
	mgr := app.NewDownloadManager(dispatch)
	mgr.SetSinkProvider(w)
	return mgr
}

// videoControlForProp 把 GX video 语义属性映射为驱动控制操作。
// 返回 ok=false 表示不是需要命令式下发的控制属性（如 src/poster/样式，仍走 SetAttr）。
func videoControlForProp(key, value string) (op, val string, ok bool) {
	switch key {
	case gxvideo.PropPlaying:
		if strings.EqualFold(value, "true") || value == "1" {
			return videoControlPlay, "", true
		}
		return videoControlPause, "", true
	case gxvideo.PropAutoplay:
		if strings.EqualFold(value, "true") || value == "1" {
			return videoControlPlay, "", true
		}
		return "", "", false
	case gxvideo.PropSeekTo:
		return videoControlSeek, value, true
	case gxvideo.PropMuted:
		return videoControlMuted, value, true
	case gxvideo.PropLoop:
		return videoControlLoop, value, true
	case "playback-rate":
		return videoControlRate, value, true
	case "volume":
		return videoControlVolume, value, true
	case gxvideo.PropPlaybackID:
		// 播放会话变更 = 重新 load（随后 autoplay/playing 会触发 play）。
		return videoControlLoad, "", true
	}
	return "", "", false
}

// applyVideoPropLocked 若 m 是 video 节点且 key 是播放控制属性，走命令式通道。
// 返回 true 表示已处理（调用方应跳过普通 SetAttr）；src/poster/样式仍走 SetAttr。
func (w *Window) applyVideoPropLocked(m *mirrorNode, key, value string) bool {
	if m == nil || !strings.EqualFold(m.kind, gxvideo.Kind) {
		return false
	}
	op, val, ok := videoControlForProp(key, value)
	if !ok {
		return false
	}
	w.driver.VideoControl(m.elem, op, val)
	return true
}

// audioControlForProp 把 GX audio 语义属性映射为驱动控制操作（与 video 同构）。
func audioControlForProp(key, value string) (op, val string, ok bool) {
	switch key {
	case gxaudio.PropPlaying:
		if strings.EqualFold(value, "true") || value == "1" {
			return audioControlPlay, "", true
		}
		return audioControlPause, "", true
	case gxaudio.PropAutoplay:
		if strings.EqualFold(value, "true") || value == "1" {
			return audioControlPlay, "", true
		}
		return "", "", false
	case gxaudio.PropSeekTo:
		return audioControlSeek, value, true
	case gxaudio.PropMuted:
		return audioControlMuted, value, true
	case gxaudio.PropLoop:
		return audioControlLoop, value, true
	case gxaudio.PropRate:
		return audioControlRate, value, true
	case gxaudio.PropVolume:
		return audioControlVolume, value, true
	case gxaudio.PropPlaybackID:
		return audioControlLoad, "", true
	}
	return "", "", false
}

// applyAudioPropLocked 若 m 是 audio 节点且 key 是播放控制属性，走命令式通道。
func (w *Window) applyAudioPropLocked(m *mirrorNode, key, value string) bool {
	if m == nil || !strings.EqualFold(m.kind, gxaudio.Kind) {
		return false
	}
	op, val, ok := audioControlForProp(key, value)
	if !ok {
		return false
	}
	w.driver.AudioControl(m.elem, op, val)
	return true
}

// NodeIDForElem 反查 DOM 元素对应的场景节点（集成层处理原生事件时用）。
func (w *Window) NodeIDForElem(e ElemID) (scene.NodeID, bool) {
	w.mu.Lock()
	defer w.mu.Unlock()
	m := w.elems[e]
	if m == nil {
		return 0, false
	}
	return m.id, true
}

// ---- 事件回投 ----

// FireEvent 把浏览器事件回投到场景树。ev.NodeID 由驱动创建元素时绑定，
// 后端据此定位 scene.Node 并构造 SyntheticEvent 冒泡派发。
func (w *Window) FireEvent(ev FiredEvent) bool {
	w.mu.Lock()
	m := w.nodes[ev.NodeID]
	w.mu.Unlock()
	if m == nil {
		return false
	}
	native := ev.Name
	se := scene.NewSyntheticEvent(native, nil, ev.Raw)
	se.X, se.Y = ev.X, ev.Y
	se.Button = ev.Button
	se.Key = ev.Key
	se.Mods = scene.Modifier(ev.Mods)
	if ev.Value != "" {
		se.SetData(scene.EventFieldValue, ev.Value)
	}
	if ev.ScrollTop != 0 || ev.ScrollLeft != 0 {
		se.SetData(scene.EventFieldScrollTop, ev.ScrollTop)
		se.SetData(scene.EventFieldScrollLeft, ev.ScrollLeft)
	}
	if ev.Width != 0 || ev.Height != 0 {
		se.SetData(scene.EventFieldWidth, ev.Width)
		se.SetData(scene.EventFieldHeight, ev.Height)
	}
	// 核心交互事件扩展字段：按事件族写入，数值统一 float64、bool 原样、触点 []TouchPoint。
	if ev.DeltaX != 0 || ev.DeltaY != 0 || ev.DeltaMode != 0 {
		se.SetData(scene.EventFieldDeltaX, ev.DeltaX)
		se.SetData(scene.EventFieldDeltaY, ev.DeltaY)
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
		se.SetData(scene.EventFieldPressure, ev.Pressure)
		se.SetData(scene.EventFieldIsPrimary, ev.IsPrimary)
	}
	if ev.Touches != nil || ev.ChangedTouches != nil {
		se.SetData(scene.EventFieldTouches, ev.Touches)
		se.SetData(scene.EventFieldChangedTouches, ev.ChangedTouches)
	}
	if ev.InputType != "" || ev.Data != "" {
		se.SetData(scene.EventFieldInputType, ev.InputType)
		se.SetData(scene.EventFieldInputData, ev.Data)
	}
	// checked 为 bool，false 也是合法值——用 Name 判定是否是 change 事件后无条件写入。
	if scene.NormalizeEventName(native).Is(scene.EvChange) {
		se.SetData(scene.EventFieldChecked, ev.Checked)
	}
	writeFullEventFields(se, ev)
	ctx := scene.EventContext{Raw: ev.Raw, Synthetic: se}
	// 命中节点由镜像反查：Node 本身不在镜像里存指针，而是从当前场景树拿。
	// 这里用一个轻量索引：mirrorNode 持有最新 *Node。
	if m.node == nil {
		return false
	}
	se.Target = m.node
	se.CurrentTarget = m.node
	return m.node.DispatchBubble(native, ctx)
}

// FireGlobalEvent 把 window 级全局事件（onResize / onScroll）回投到场景树：
// 深度优先遍历，对所有注册了 native handler 的节点构造统一合成事件并冒泡派发。
// 返回收到事件的节点数。与 Skia Window.Resize 同口径。
func (w *Window) FireGlobalEvent(native string, f FiredEvent) int {
	w.mu.Lock()
	root := w.sceneRoot
	w.mu.Unlock()
	count := 0
	dispatchGlobal(root, native, f, &count)
	return count
}

// dispatchGlobal 递归遍历，对注册 native handler 的节点派发（含 X/Y/scroll/size 字段）。
func dispatchGlobal(n *scene.Node, native string, f FiredEvent, count *int) {
	if n == nil {
		return
	}
	if n.Handler(native) != nil {
		se := scene.NewSyntheticEvent(native, n, f.Raw)
		se.X, se.Y = f.X, f.Y
		if f.Value != "" {
			se.SetData(scene.EventFieldValue, f.Value)
		}
		if f.ScrollTop != 0 || f.ScrollLeft != 0 {
			se.SetData(scene.EventFieldScrollTop, f.ScrollTop)
			se.SetData(scene.EventFieldScrollLeft, f.ScrollLeft)
		}
		if f.Width != 0 || f.Height != 0 {
			se.SetData(scene.EventFieldWidth, f.Width)
			se.SetData(scene.EventFieldHeight, f.Height)
		}
		writeFullEventFields(se, f)
		n.DispatchBubble(native, scene.EventContext{Raw: f.Raw, Synthetic: se})
		*count += 1
	}
	for _, c := range n.Children {
		dispatchGlobal(c, native, f, count)
	}
}

// writeFullEventFields 把 FiredEvent 的全量事件扩展字段写入合成事件的 Data，
// 与具体派发路径无关（FireEvent / dispatchGlobal 共用）。只写有值的字段，避免
// 零值污染 Data；bool 字段（Persisted/Muted）在 true 时才写，口径与后端一致。
func writeFullEventFields(se *scene.SyntheticEvent, f FiredEvent) {
	if f.DataTransfer != "" {
		se.SetData(scene.EventFieldDataTransfer, f.DataTransfer)
	}
	if f.AnimationName != "" {
		se.SetData(scene.EventFieldAnimationName, f.AnimationName)
	}
	if f.PropertyName != "" {
		se.SetData(scene.EventFieldPropertyName, f.PropertyName)
	}
	if f.ElapsedTime != 0 {
		se.SetData(scene.EventFieldElapsedTime, f.ElapsedTime)
	}
	if f.PseudoElement != "" {
		se.SetData(scene.EventFieldPseudoElement, f.PseudoElement)
	}
	if f.VisibilityState != "" {
		se.SetData(scene.EventFieldVisibilityState, f.VisibilityState)
	}
	if f.Persisted {
		se.SetData(scene.EventFieldPersisted, true)
	}
	if f.CurrentTime != 0 {
		se.SetData(scene.EventFieldCurrentTime, f.CurrentTime)
	}
	if f.Duration != 0 {
		se.SetData(scene.EventFieldDuration, f.Duration)
	}
	if f.Volume != 0 {
		se.SetData(scene.EventFieldVolume, f.Volume)
	}
	if f.Muted {
		se.SetData(scene.EventFieldMuted, true)
	}
	if f.ClipboardData != "" {
		se.SetData(scene.EventFieldClipboardData, f.ClipboardData)
	}
	if f.CompositionData != "" {
		se.SetData(scene.EventFieldCompositionData, f.CompositionData)
	}
}

// ---- 内部：镜像重建与增量补丁 ----

func (w *Window) rebuildLocked(root *scene.Node) {
	// 清空旧镜像并销毁元素（保留 root 容器）。
	for id, m := range w.elems {
		if m.elem != w.root {
			w.driver.Destroy(m.elem)
		}
		delete(w.elems, id)
	}
	w.nodes = map[scene.NodeID]*mirrorNode{}
	if root == nil {
		return
	}
	for _, c := range root.Children {
		w.buildLocked(c, w.root, 0)
	}
}

// buildLocked 递归把节点建成 DOM 并登记镜像。返回该节点对应的元素。
// before 非 0 时，本层产生的真实元素插到该锚点之前（用于增量插入子树）；
// 连续插到同一锚点前会保持子树顺序（后插的排在先插的后面）。递归子节点时传 0。
func (w *Window) buildLocked(n *scene.Node, parent ElemID, before ElemID) ElemID {
	if n == nil {
		return 0
	}
	// 富文本节点虽是 NodeText（供 skia 测量/无障碍用纯文本），但 web 端必须
	// 建成真实 span 元素才能用 innerHTML 一次写入多段着色，故绕过文本节点分支。
	_, isRich := scene.RichTextFromProps(n.Props)
	if (n.Kind == "#text" || n.Type == scene.NodeText) && !isRich {
		e := w.driver.Create("#text", n.ID)
		m := newMirrorNode(n.ID, e, "#text")
		m.node = n
		m.text = n.Text
		w.registerLocked(m)
		w.driver.SetText(e, n.Text)
		w.driver.InsertBefore(parent, e, before)
		return e
	}
	if n.Kind == "#frag" || n.Kind == "#root" || n.Type == scene.NodeFragment {
		// 透明节点：子节点直接挂到 parent，不产生 DOM 元素。
		// 但仍登记一个指向 parent 的"透明镜像"（只进 nodes、不进 elems）：For/Branch
		// 的增删指令以该透明节点的 NodeID 为父（ChangeInsertBefore.NodeID），定位时
		// 用它拿到真实 DOM 父元素。若不登记，父定位失败会回退到 w.root，导致 For
		// 新增的列表项被插到页面根容器（表现为新行跑到界面最底部）。
		m := newMirrorNode(n.ID, parent, "#frag")
		m.node = n
		w.nodes[n.ID] = m
		for _, c := range n.Children {
			childElem := w.buildLocked(c, parent, before)
			if m.firstElem == 0 {
				m.firstElem = childElem
			}
		}
		return 0
	}
	createKind := n.Kind
	if isRich && (createKind == "#text" || createKind == "") {
		createKind = "span" // 富文本节点必须有真实元素承载 innerHTML
	}
	e := w.driver.Create(createKind, n.ID)
	m := newMirrorNode(n.ID, e, createKind)
	m.node = n
	if isRich {
		m.text = n.Text
	}
	w.registerLocked(m)

	// 属性/样式：展平后的标量写属性，事件名单独注册监听。
	// rich-text 是结构化分段值，走 innerHTML 一次写入（不进标量属性循环）。
	// 富文本节点的选区配色来自节点 &::selection 子表，选中区间由 selection-range
	// 标量给出（rune 索引），后端据此给分段打 Selected 再叠加配色。
	if rt, ok := scene.RichTextFromProps(n.Props); ok {
		sel := scene.SelectionFromProps(n.Props)
		selRange := scene.SelectionRangeFromProps(n.Props)
		m.selection = sel
		m.selectionRange = selRange
		h := richHTML(rt, sel, selRange)
		w.driver.SetRichText(e, h)
		m.richHTML = h
	}
	// 属性写入顺序必须确定：CSS background 简写与子属性（background-image/
	// position/size/repeat/background-color）互相影响，Go map 随机遍历会让同一
	// 场景每次渲染得到不同的背景（浏览器 golden 实测 6 次里 2 次子属性被重置）。
	// 按 key 排序写入，保证三端同场景、每次渲染结果一致。
	propKeys := make([]string, 0, len(n.Props))
	for k := range n.Props {
		if k == scene.PropRichText {
			continue
		}
		propKeys = append(propKeys, k)
	}
	sort.Strings(propKeys)
	for _, k := range propKeys {
		v := n.Props[k]
		if k == scene.PropRichText {
			continue
		}
		// 富文本节点的文字颜色已由 innerHTML 分段承载；跳过 gradient-text 与渐变 bg，
		// 否则 background-clip:text + color:transparent 会把 innerHTML 的字全部透明化。
		if isRich && (k == "gradient-text" || (k == "bg" && strings.HasPrefix(strings.TrimSpace(scalarString(v)), "linear-gradient("))) {
			continue
		}
		s := scalarString(v)
		if s == "" {
			continue
		}
		// video/audio 播放控制属性走命令式通道（play/pause/seek/...），其余仍写 DOM 属性。
		if w.applyVideoPropLocked(m, k, s) || w.applyAudioPropLocked(m, k, s) {
			m.attrs[k] = s
			continue
		}
		w.driver.SetAttr(e, k, s)
		m.attrs[k] = s
	}
	for name := range n.Handlers {
		ev := string(scene.NormalizeEventName(name))
		w.attachHandlerLocked(m, ev, name)
	}
	// canvas 分流：命令式 getContext() 同时写 v1 ops + v2 cmds，优先走 v2
	// 增量位图；静态矢量组件（icon/select/media）只写 v1，保持全量重放。
	if cmds, ok := n.Props["canvas-cmds"].(string); ok {
		m.canvasV2 = true
		w.driver.CanvasCmds(e, cmds)
	} else if ops, ok := n.Props["canvas-ops"].(string); ok {
		w.driver.CanvasOps(e, ops)
	}
	w.driver.InsertBefore(parent, e, before)
	// 富文本节点的全部可见内容已在 rich-text 的 innerHTML 里；其子节点只是
	// 供 skia 测量用的纯文本镜像，渲染到 web 会造成文字重复显示，故跳过。
	if !isRich {
		for _, c := range n.Children {
			w.buildLocked(c, e, 0)
		}
	}
	return e
}

// registerLocked 登记镜像（重名节点先销毁旧的，避免泄漏）。
func (w *Window) registerLocked(m *mirrorNode) {
	if old := w.nodes[m.id]; old != nil {
		delete(w.elems, old.elem)
		w.driver.Destroy(old.elem)
	}
	w.nodes[m.id] = m
	w.elems[m.elem] = m
}

// attachHandlerLocked 为节点注册一个事件监听。闭包捕获 NodeID 与原生事件名，
// 回调时走 FireEvent 统一回投路径。
func (w *Window) attachHandlerLocked(m *mirrorNode, ev, native string) {
	// ev 为驼峰规范化名（如 mouseEnter），浏览器 addEventListener 只认全小写
	// DOM 名（mouseenter）——必须转 DOMEventName，否则新事件根本不会触发。
	domName := scene.Event(ev).DOMEventName()
	if _, ok := m.handlers[domName]; ok {
		return
	}
	id := m.id
	cb := func(f FiredEvent) {
		f.Name = native
		f.NodeID = id
		w.FireEvent(f)
	}
	m.handlers[domName] = cb
	w.driver.Listen(m.elem, domName, cb)
}

// destroyTreeLocked 递归销毁一棵子树在 DOM 侧的镜像与元素。透明 #frag 无独立元素，
// 仅递归其子节点；真实节点销毁 DOM 元素并从 nodes/elems 索引移除。
func (w *Window) destroyTreeLocked(n *scene.Node) {
	if n == nil {
		return
	}
	m := w.nodes[n.ID]
	if m != nil && m.kind != "#frag" {
		w.driver.Destroy(m.elem)
		delete(w.elems, m.elem)
	}
	delete(w.nodes, n.ID)
	for _, c := range n.Children {
		w.destroyTreeLocked(c)
	}
}

// beforeElemLocked 把锚点 NodeID 解析为 DOM 元素。透明 #frag 节点本身无 DOM 元素，
// 作为 before 锚点时要落到它的第一个真实子元素（"插到该项之前"= 插到该项首个 DOM 元素前）。
func (w *Window) beforeElemLocked(id scene.NodeID) ElemID {
	if id == 0 {
		return 0
	}
	bm := w.nodes[id]
	if bm == nil {
		return 0
	}
	if bm.kind == "#frag" {
		return bm.firstElem
	}
	return bm.elem
}

// applyChangesLocked 按 Change 序列打增量补丁。结构指令按 ChildID 定位元素，
// 属性/文本/事件按 NodeID 定位。遇到无法定位的 ID 安全跳过（等下帧 FullSync）。
func (w *Window) applyChangesLocked(changes []scene.Change, root *scene.Node) {
	// 预扫描本批里的 v2 命令节点：命令式 canvas 每帧同时 record v1 ops + v2 cmds，
	// 且 ops 在前。先记住哪些节点有 cmds，处理 ops 时才能跳过 v1 全量重放，
	// 避免覆盖 v2 持久画布。
	v2Nodes := map[scene.NodeID]bool{}
	for _, c := range changes {
		if c.Kind == scene.ChangeSetAttr && c.Key == "canvas-cmds" {
			v2Nodes[scene.ParseNodeID(c.NodeID)] = true
		}
	}
	for _, c := range changes {
		id := scene.ParseNodeID(c.NodeID)
		m := w.nodes[id]
		switch c.Kind {
		case scene.ChangeSetAttr:
			if m == nil {
				continue
			}
			if c.Key == scene.PropRichText {
				// 富文本：一次 innerHTML 写入所有着色分段（含选区配色叠加）。
				var h string
				if rt, ok := c.Value.(scene.RichText); ok {
					h = richHTML(rt, m.selection, m.selectionRange)
				}
				if h != m.richHTML {
					w.driver.SetRichText(m.elem, h)
					m.richHTML = h
				}
				continue
			}
			// selection 子表 / selection-range 变化：更新镜像并重新序列化富文本，
			// 使键盘选区移动与主题切换都即时反映到选区色块。
			if (c.Key == scene.PropSelection || c.Key == scene.PropSelectionRange) && m.richHTML != "" {
				if c.Key == scene.PropSelection {
					m.selection = scene.SelectionFromProps(map[string]any{c.Key: c.Value})
				} else {
					m.selectionRange = scene.SelectionRangeFromProps(map[string]any{c.Key: c.Value})
				}
				if m.node != nil {
					if rt, ok := scene.RichTextFromProps(m.node.Props); ok {
						h := richHTML(rt, m.selection, m.selectionRange)
						if h != m.richHTML {
							w.driver.SetRichText(m.elem, h)
							m.richHTML = h
						}
					}
				}
				// 标量属性仍需下传给驱动（如 &::selection 写 CSS 变量供鼠标拖选用）。
				s := scalarString(c.Value)
				w.driver.SetAttr(m.elem, c.Key, s)
				m.attrs[c.Key] = s
				continue
			}
			// 富文本节点忽略 gradient-text 与渐变 bg（颜色由 innerHTML 承载）。
			if m.richHTML != "" && (c.Key == "gradient-text" || (c.Key == "bg" && strings.HasPrefix(strings.TrimSpace(scalarString(c.Value)), "linear-gradient("))) {
				continue
			}
			s := scalarString(c.Value)
			// video/audio 播放控制属性走命令式通道。
			if w.applyVideoPropLocked(m, c.Key, s) || w.applyAudioPropLocked(m, c.Key, s) {
				m.attrs[c.Key] = s
				continue
			}
			w.driver.SetAttr(m.elem, c.Key, s)
			m.attrs[c.Key] = s
			// canvas 分流：v2 命令优先；命令式 canvas 的 v1 ops 双写被忽略，
			// 静态矢量组件（无 cmds）仍走 v1。
			if c.Key == "canvas-cmds" {
				m.canvasV2 = true
				w.driver.CanvasCmds(m.elem, s)
			} else if c.Key == "canvas-ops" && !m.canvasV2 && !v2Nodes[id] {
				w.driver.CanvasOps(m.elem, s)
			}
		case scene.ChangeSetText:
			if m == nil {
				continue
			}
			// 富文本节点的内容由 innerHTML 承载；纯文本变化已随 rich-text 一起下发，
			// 此处跳过 SetText，否则会抹掉着色 span。
			if m.richHTML != "" {
				continue
			}
			s := scalarString(c.Value)
			w.driver.SetText(m.elem, s)
			m.text = s
		case scene.ChangeSetHandler:
			if m == nil {
				continue
			}
			ev := string(scene.NormalizeEventName(c.Key))
			w.attachHandlerLocked(m, ev, c.Key)
		case scene.ChangeRemoveChild:
			cid := scene.ParseNodeID(c.ChildID)
			if child := w.nodes[cid]; child != nil {
				if child.kind == "#frag" {
					// 透明节点无独立 DOM 元素（elem 指向父容器，绝不能 Destroy）。
					// 递归销毁其子树里的真实元素并清理镜像。
					if sub, ok := c.Value.(*scene.Node); ok && sub != nil {
						w.destroyTreeLocked(sub)
					}
				} else {
					w.driver.Destroy(child.elem)
					delete(w.elems, child.elem)
				}
				delete(w.nodes, cid)
			}
		case scene.ChangeReplaceChildren:
			// 兜底：整体重建该节点的子树。该指令语义是「Children 被整体重建，
			// 按 NodeID 重读」——最稳妥的做法是从 Root 重建整棵树；增量属性路径
			// 已覆盖叶子热更新，结构变更频率低，全量重建的代价可接受。
			if m == nil {
				continue
			}
			w.rebuildLocked(root)
			return
		case scene.ChangeInsertBefore:
			cid := scene.ParseNodeID(c.ChildID)
			before := scene.ParseNodeID(c.BeforeID)
			beforeElem := w.beforeElemLocked(before)
			parentElem := w.root
			if m != nil {
				parentElem = m.elem
			}
			if sub, ok := c.Value.(*scene.Node); ok && sub != nil {
				// 子树顶层真实元素必须插到锚点之前，不能 append 到末尾——
				// 否则 For 从右往左发的插入会倒序（新行变 8,7,6）。
				w.buildLocked(sub, parentElem, beforeElem)
			} else if child := w.nodes[cid]; child != nil {
				w.driver.InsertBefore(parentElem, child.elem, beforeElem)
			}
		case scene.ChangeMoveChild:
			cid := scene.ParseNodeID(c.ChildID)
			before := scene.ParseNodeID(c.BeforeID)
			child := w.nodes[cid]
			if child == nil || m == nil {
				continue
			}
			beforeElem := w.beforeElemLocked(before)
			w.driver.InsertBefore(m.elem, child.elem, beforeElem)
		}
	}
	// 刷新 node 指针（结构变化后 m.node 可能指向旧节点）。
	w.refreshNodePtrs(root)
}

func (w *Window) refreshNodePtrs(root *scene.Node) {
	var walk func(*scene.Node)
	walk = func(n *scene.Node) {
		if n == nil {
			return
		}
		if m := w.nodes[n.ID]; m != nil {
			m.node = n
		}
		for _, c := range n.Children {
			walk(c)
		}
	}
	walk(root)
}

// scalarString 把 props/change 的标量值转为属性字符串。函数/complex/结构体等非
// 标量返回空串（事件走单独通道，组件子树不写属性）。
func scalarString(v any) string {
	switch x := v.(type) {
	case nil:
		return ""
	case string:
		return x
	case bool:
		return strconv.FormatBool(x)
	case int:
		return strconv.Itoa(x)
	case int64:
		return strconv.FormatInt(x, 10)
	case int32:
		return strconv.FormatInt(int64(x), 10)
	case float64:
		return strconv.FormatFloat(x, 'g', -1, 64)
	case float32:
		return strconv.FormatFloat(float64(x), 'g', -1, 32)
	default:
		// 某些样式的数字以 json.Number / fmt.Stringer 形态出现，兜底处理。
		if s, ok := v.(fmt.Stringer); ok {
			return s.String()
		}
		return ""
	}
}

// isStyleAttr 供测试/调试：判断一个键是否是受限样式属性。
func isStyleAttr(key string) bool {
	return isStyleKey(strings.TrimPrefix(key, "&:"))
}
