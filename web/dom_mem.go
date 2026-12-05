//go:build !js || !wasm

package web

import (
	"strconv"
	"strings"
	"sync"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// memDriver 是内存 DOM 驱动，用于 native 单测、快照断言与无浏览器的 headless 场景。
// 它维护一棵与浏览器 DOM 同构的镜像树，字段命名刻意对齐真实 DOM 便于对照。
type memDriver struct {
	mu      sync.Mutex
	next    ElemID
	elements map[ElemID]*memElem
	root    ElemID
	events  []memFired // 已触发事件记录（观测面）
	globalListeners map[string]func(FiredEvent) // window 级事件回调（测试触发）
}

type memElem struct {
	id       ElemID
	nodeID   scene.NodeID
	kind     string
	text     string
	attrs    map[string]string
	styles   map[string]string
	canvas    []string // v1 canvas 指令 JSON 历史
	canvasCmd []string // v2 位图命令流 JSON 历史（每次 CanvasCmds 追加）
	richHTML  string   // 最近一次 innerHTML 写入的富文本片段（测试断言用）
	// animation / animation-keyframes 顺序不定，缓存后统一重算 CSS animation。
	animValue  string
	animFrames string
	// RN 拆分阴影：五个属性到达顺序不定，缓存后统一合成 box-shadow。
	shColor, shOX, shOY, shOpacity, shRadius string
	explicitShadow                          bool // 显式 box-shadow 优先
	parent   ElemID
	children []ElemID
	listeners map[string]func(FiredEvent)
	focused  bool
	rect     memRect
	// video 命令式状态镜像：native 下没有真实播放器，VideoControl 改这里，
	// VideoState 读这里，供 ref VideoHandle 端到端断言。
	video VideoStateData
	// audio 命令式状态镜像（同 video，供 ref AudioHandle native 断言）。
	audio AudioStateData
}

type memRect struct{ x, y, w, h float32; ok bool }

type memFired struct {
	Elem  ElemID
	Event FiredEvent
}

func newMemDriver() *memDriver {
	d := &memDriver{elements: map[ElemID]*memElem{}, globalListeners: map[string]func(FiredEvent){}}
	d.root = d.Create("#root", 0)
	return d
}

func (d *memDriver) Create(kind string, id scene.NodeID) ElemID {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.next++
	e := &memElem{
		id: d.next, nodeID: id, kind: kind,
		attrs: map[string]string{}, styles: map[string]string{},
		listeners: map[string]func(FiredEvent){},
	}
	d.elements[e.id] = e
	return e.id
}

func (d *memDriver) Mount(e ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el, root := d.elements[e], d.elements[d.root]
	if el == nil || root == nil || e == d.root {
		return
	}
	if el.parent != 0 {
		if old := d.elements[el.parent]; old != nil {
			old.children = removeID(old.children, e)
		}
	}
	root.children = append(root.children, e)
	el.parent = d.root
}

func (d *memDriver) Destroy(e ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.destroyLocked(e)
}

func (d *memDriver) destroyLocked(e ElemID) {
	el := d.elements[e]
	if el == nil {
		return
	}
	for _, c := range el.children {
		d.destroyLocked(c)
	}
	if p := d.elements[el.parent]; p != nil {
		p.children = removeID(p.children, e)
	}
	delete(d.elements, e)
}

func (d *memDriver) InsertBefore(parent, child, before ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	p, c := d.elements[parent], d.elements[child]
	if p == nil || c == nil {
		return
	}
	if c.parent != 0 {
		if old := d.elements[c.parent]; old != nil {
			old.children = removeID(old.children, child)
		}
	}
	idx := len(p.children)
	if before != 0 {
		for i, id := range p.children {
			if id == before {
				idx = i
				break
			}
		}
	}
	p.children = append(p.children, 0)
	copy(p.children[idx+1:], p.children[idx:])
	p.children[idx] = child
	c.parent = parent
}

func (d *memDriver) SetAttr(e ElemID, key, value string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return
	}
	// ::selection 伪元素子表按 Web 端等价语义记录成两个自定义属性，
	// 让 native 测试能断言与浏览器一致的落地形态（见 js 驱动 SetAttr）。
	if isSelectionKey(key) {
		bg, fg := selectionVars(value)
		if bg == "" {
			delete(el.styles, selectionVarBg)
		} else {
			el.styles[selectionVarBg] = cssValue("bg", bg)
		}
		if fg == "" {
			delete(el.styles, selectionVarFg)
		} else {
			el.styles[selectionVarFg] = cssValue("color", fg)
		}
		return
	}
	// animation / animation-keyframes 与浏览器同构：缓存后统一重算，
	// 自定义关键帧按内容 hash 命名（mem 驱动只需记录最终 animation 值，
	// @keyframes 实体由 js 驱动注入；mem 侧把帧名写进 animation 供断言）。
	if strings.EqualFold(key, "animation") || strings.EqualFold(key, "animation-keyframes") {
		if strings.EqualFold(key, "animation") {
			el.animValue = value
		} else {
			el.animFrames = value
		}
		var css string
		if strings.TrimSpace(el.animFrames) != "" {
			kfName := keyframesCSSName(el.animFrames)
			if buildKeyframesCSS(el.animFrames, kfName) != "" {
				css = animationCSSWithKeyframes(el.animValue, kfName)
			}
		}
		if css == "" {
			css = animationCSS(el.animValue)
		}
		if css == "" {
			delete(el.styles, "animation")
		} else {
			el.styles["animation"] = css
		}
		return
	}
	// RN 拆分阴影：缓存后统一合成 box-shadow（与 js 驱动 / animation 同构）。
	if isRNShadowKey(key) && !el.explicitShadow {
		lk := strings.ToLower(strings.TrimSpace(key))
		switch lk {
		case "shadow-color":
			el.shColor = value
		case "shadow-offset-x":
			el.shOX = value
		case "shadow-offset-y":
			el.shOY = value
		case "shadow-opacity":
			el.shOpacity = value
		case "shadow-radius":
			el.shRadius = value
		}
		if css := rnShadowCSS(el.shColor, el.shOX, el.shOY, el.shOpacity, el.shRadius); css != "" {
			el.styles["box-shadow"] = css
		} else {
			delete(el.styles, "box-shadow")
		}
		return
	}
	// RN paddingHorizontal/paddingVertical：CSS 无此属性，展开成逐边键写入
	// （与 js 驱动同构；逐边键自身不会再触发展开）。存原始值，与通用样式一致。
	if edges := expandRNPaddingShorthand(key, value); edges != nil {
		for _, kv := range edges {
			if kv[1] == "" {
				delete(el.styles, kv[0])
			} else {
				el.styles[kv[0]] = kv[1]
			}
		}
		return
	}
	if isStyleKey(key) {
		if strings.EqualFold(key, "box-shadow") {
			el.explicitShadow = value != ""
		}
		if value == "" {
			delete(el.styles, key)
		} else {
			el.styles[key] = value
		}
		return
	}
	if value == "" {
		delete(el.attrs, key)
	} else {
		el.attrs[key] = value
	}
}

func (d *memDriver) RemoveAttr(e ElemID, key string) {
	d.SetAttr(e, key, "")
}

func (d *memDriver) SetText(e ElemID, text string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.text = text
	}
}

func (d *memDriver) SetRichText(e ElemID, richHTML string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.richHTML = richHTML
	}
}

func (d *memDriver) Listen(e ElemID, event string, cb func(FiredEvent)) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.listeners[event] = cb
	}
}

// ListenGlobal 记录 window 级事件回调（测试用）。
func (d *memDriver) ListenGlobal(name string, cb func(FiredEvent)) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if d.globalListeners == nil {
		d.globalListeners = map[string]func(FiredEvent){}
	}
	d.globalListeners[name] = cb
}

// FireGlobal 触发一个 window 级事件（测试辅助）。
func (d *memDriver) FireGlobal(name string, ev FiredEvent) {
	d.mu.Lock()
	cb := d.globalListeners[name]
	d.mu.Unlock()
	if cb != nil {
		cb(ev)
	}
}

func (d *memDriver) Focus(e ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	for _, el := range d.elements {
		el.focused = false
	}
	if el := d.elements[e]; el != nil {
		el.focused = true
	}
}

func (d *memDriver) Rect(e ElemID) (x, y, w, h float32, ok bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		return el.rect.x, el.rect.y, el.rect.w, el.rect.h, el.rect.ok
	}
	return 0, 0, 0, 0, false
}

func (d *memDriver) ComputedStyle(e ElemID, state string) map[string]string {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return map[string]string{}
	}
	out := map[string]string{}
	for k, v := range el.styles {
		out[k] = v
	}
	// mem 驱动不做真实伪状态计算：把 "&:hover" 这类子表在显式请求时叠加进去，
	// 便于 native 单测验证伪状态读取路径。
	if state != "" {
		sub := "&:" + strings.TrimPrefix(state, "&:")
		for k, v := range el.styles {
			if strings.HasPrefix(k, sub+".") {
				out[strings.TrimPrefix(k, sub+".")] = v
			}
		}
	}
	return out
}

func (d *memDriver) CanvasOps(e ElemID, opsJSON string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.canvas = append(el.canvas, opsJSON)
	}
}

func (d *memDriver) CanvasCmds(e ElemID, cmdsJSON string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.canvasCmd = append(el.canvasCmd, cmdsJSON)
	}
}

// VideoControl 在内存镜像上记录命令式播放控制，供 native 单测断言。
func (d *memDriver) VideoControl(e ElemID, op, value string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "video") {
		return
	}
	f, _ := strconv.ParseFloat(value, 64)
	switch op {
	case videoControlPlay:
		el.video.Paused = false
	case videoControlPause:
		el.video.Paused = true
	case videoControlLoad:
		el.video.CurrentTime = 0
		el.video.Ended = false
		el.video.Paused = true
		if el.video.PlaybackRate == 0 {
			el.video.PlaybackRate = 1
		}
	case videoControlSeek:
		el.video.CurrentTime = f
		el.video.Ended = false
	case videoControlMuted:
		el.video.Muted = value == "true" || value == "1"
	case videoControlLoop:
		el.video.Loop = value == "true" || value == "1"
	case videoControlRate:
		if f > 0 {
			el.video.PlaybackRate = f
		}
	case videoControlVolume:
		el.video.Volume = f
	}
}

// VideoState 读内存镜像的播放状态。ok=false 表示元素无效/非 video。
func (d *memDriver) VideoState(e ElemID) (VideoStateData, bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "video") {
		return VideoStateData{}, false
	}
	return el.video, true
}

// SetVideoState 测试辅助：直接注入镜像的播放状态（模拟播放进度/元数据就绪）。
func (d *memDriver) SetVideoState(e ElemID, st VideoStateData) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.video = st
	}
}

// AudioControl 改内存镜像的播放状态（同 VideoControl）。
func (d *memDriver) AudioControl(e ElemID, op, value string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "audio") {
		return
	}
	f, _ := strconv.ParseFloat(value, 64)
	switch op {
	case audioControlPlay:
		el.audio.Paused = false
	case audioControlPause:
		el.audio.Paused = true
	case audioControlLoad:
		el.audio.CurrentTime = 0
		el.audio.Ended = false
		el.audio.Paused = true
		if el.audio.PlaybackRate == 0 {
			el.audio.PlaybackRate = 1
		}
	case audioControlSeek:
		el.audio.CurrentTime = f
		el.audio.Ended = false
	case audioControlMuted:
		el.audio.Muted = value == "true" || value == "1"
	case audioControlLoop:
		el.audio.Loop = value == "true" || value == "1"
	case audioControlRate:
		if f > 0 {
			el.audio.PlaybackRate = f
		}
	case audioControlVolume:
		el.audio.Volume = f
	}
}

// AudioState 读内存镜像的播放状态。ok=false 表示元素无效/非 audio。
func (d *memDriver) AudioState(e ElemID) (AudioStateData, bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "audio") {
		return AudioStateData{}, false
	}
	return el.audio, true
}

// SetAudioState 测试辅助：直接注入镜像的播放状态。
func (d *memDriver) SetAudioState(e ElemID, st AudioStateData) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.audio = st
	}
}

// ---- 观测面（测试断言用） ----

// Fire 模拟浏览器触发一次事件：定位元素 → 调用其监听 → 记录。
func (d *memDriver) Fire(e ElemID, ev FiredEvent) bool {
	d.mu.Lock()
	el := d.elements[e]
	if el == nil {
		d.mu.Unlock()
		return false
	}
	cb := el.listeners[ev.Name]
	ev.NodeID = el.nodeID
	d.events = append(d.events, memFired{Elem: e, Event: ev})
	d.mu.Unlock()
	if cb != nil {
		cb(ev)
		return true
	}
	return false
}

// Element 返回元素快照副本（不可变观测面）。
func (d *memDriver) Element(e ElemID) *memElem {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return nil
	}
	cp := *el
	cp.attrs = map[string]string{}
	for k, v := range el.attrs { cp.attrs[k] = v }
	cp.styles = map[string]string{}
	for k, v := range el.styles { cp.styles[k] = v }
	cp.children = append([]ElemID(nil), el.children...)
	cp.canvas = append([]string(nil), el.canvas...)
	cp.canvasCmd = append([]string(nil), el.canvasCmd...)
	cp.listeners = nil
	return &cp
}

// Root 返回内存 DOM 根句柄。
func (d *memDriver) Root() ElemID { return d.root }

// SetRect 注入布局矩形（测试 Measurer 用）。
func (d *memDriver) SetRect(e ElemID, x, y, w, h float32) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.rect = memRect{x, y, w, h, true}
	}
}

// FiredEvents 返回已触发事件记录副本。
func (d *memDriver) FiredEvents() []memFired {
	d.mu.Lock()
	defer d.mu.Unlock()
	return append([]memFired(nil), d.events...)
}

func removeID(ids []ElemID, id ElemID) []ElemID {
	for i, v := range ids {
		if v == id {
			return append(ids[:i], ids[i+1:]...)
		}
	}
	return ids
}
