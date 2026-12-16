//go:build js && wasm

package web

import (
	"fmt"
	"strconv"
	"strings"
	"sync"
	"syscall/js"

	"github.com/robertpanvip/gox-core/runtime/canvas"
	sce "github.com/robertpanvip/gox-core/runtime/scene"
)

// jsDriver 是 syscall/js 驱动：直接操作浏览器 DOM。它是 memDriver 的镜像实现，
// 共享同一套 Driver 契约；后端核心无需知道运行在哪个平台。
type jsDriver struct {
	mu       sync.Mutex
	next     ElemID
	elements map[ElemID]*jsElem
	root     js.Value // 挂载容器
	doc      js.Value
	win      js.Value
	funcs    []js.Func // 保活：js.Func 被 GC 后回调失效

	// selectionInjected 标记全局 ::selection 规则是否已注入（懒加载一次）。
	selectionInjected bool
	// animationInjected 标记全局 @keyframes 规则是否已注入（懒加载一次）。
	animationInjected bool
	// injectedKeyframes 记录已注入的自定义 @keyframes 帧名（幂等，避免重复 append）。
	injectedKeyframes map[string]bool

	// RAF 投递：同一帧内多次 Post 只登记一次 requestAnimationFrame。
	// 浏览器在下一帧回调里统一 drain，避免事件处理期间同步重入 DOM 提交。
	rafOnce      js.Func
	rafQueue     []func()
	rafScheduled bool
	// playCatch 是 video.play() Promise 的 .catch 空回调，保活防止被 GC 后失效。
	playCatch      js.Func
	playCatchReady bool
}

type jsElem struct {
	id        ElemID
	nodeID    sce.NodeID
	v         js.Value
	kind      string
	listeners map[string]js.Func
	canvasCtx js.Value
	canvasV2  canvasV2Surface    // v2 位图命令流执行状态（持久画布 + 游标）
	canvasSink *jsCanvasSink     // v2 绘制器（实现 CanvasSink，持有 ctx 与路径状态）
	// animation 与 animation-keyframes 分别到达、顺序不定；缓存两者，任一变化时
	// 统一重算 CSS animation，保证自定义关键帧与简写串正确组合。
	animValue  string
	animFrames string
	// RN 拆分阴影：五个属性到达顺序不定，缓存后统一合成 box-shadow。
	shColor, shOX, shOY, shOpacity, shRadius string
	explicitShadow                          bool // 显式 box-shadow 优先，屏蔽拆分合成
	// 连续圆角：corner-style 与 border-radius 到达顺序不定，缓存两者统一重算。
	// radiusRaw 存未经 1.24× 放大的原始 border-radius 值。
	cornerContinuous bool
	radiusRaw        string
}

func newJSDriver(root js.Value) *jsDriver {
	d := &jsDriver{
		elements:          map[ElemID]*jsElem{},
		injectedKeyframes: map[string]bool{},
		doc:               js.Global().Get("document"),
		win:               js.Global(),
	}
	if !root.Truthy() {
		root = d.doc.Get("body")
	}
	d.root = root
	d.rafOnce = js.FuncOf(func(this js.Value, args []js.Value) any {
		d.runRAF()
		return nil
	})
	d.funcs = append(d.funcs, d.rafOnce)
	return d
}

// postRAF 把 fn 排进下一帧。
//
// 去重说明（rafScheduled）：早期实现用「同帧只注册一次 RAF」去重。但 Go 1.27
// 栈切换（pause/PAUSE）事件机存在「pause 后第一个事件仅复位 PAUSE、回调不执行」
// 的行为：首个 RAF 回调被吃掉后 runRAF 永不执行，rafScheduled 永久卡 true，
// 队列无限积压——表现为 web 端 UI 冻结在首帧（playground 全部交互失效的根因）。
// 改为每次 post 都注册 RAF：runRAF 幂等（空队列空跑），浏览器同帧合并回调，
// 即使个别回调被事件机吃掉，后续注册仍会驱动队列消费。
func (d *jsDriver) postRAF(fn func()) {
	if fn == nil {
		return
	}
	d.mu.Lock()
	d.rafQueue = append(d.rafQueue, fn)
	d.rafScheduled = true
	d.win.Call("requestAnimationFrame", d.rafOnce)
	// 诊断通道：把回调暴露到 window，供 E2E 手动驱动/验证注册链。
	js.Global().Set("__gxRAF", d.rafOnce)
	d.mu.Unlock()
}

// runRAF 执行并清空本帧队列。在锁外调用 fn，允许回调继续 Post 下一帧。
func (d *jsDriver) runRAF() {
	d.mu.Lock()
	q := d.rafQueue
	d.rafQueue = nil
	d.rafScheduled = false
	d.mu.Unlock()
	for _, fn := range q {
		fn()
	}
}

// Post 实现 app.UIExecutor：把任务投递到浏览器下一帧执行。
// UIExecutorDispatcher 已对同一帧内的多次 RequestFrame 去抖，因此一次点击/按键
// 只会提交一帧 DOM 补丁，且事件回调本身不再被同步绘制阻塞。
func (w *Window) Post(fn func()) error {
	if fn == nil {
		return nil
	}
	w.mu.Lock()
	closed := w.closed
	w.mu.Unlock()
	if closed {
		return fmt.Errorf("web: 窗口已关闭，无法投递 RAF 任务")
	}
	d, ok := w.driver.(*jsDriver)
	if !ok {
		return fmt.Errorf("web: RAF 投递需要 js 驱动")
	}
	d.postRAF(fn)
	return nil
}

// Mount 把元素挂到宿主容器（document.querySelector 选中的节点，缺省 body）。
func (d *jsDriver) Mount(e ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		d.root.Call("appendChild", el.v)
	}
}

func (d *jsDriver) Create(kind string, id sce.NodeID) ElemID {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.next++
	var v js.Value
	if kind == "#text" {
		v = d.doc.Call("createTextNode", "")
	} else {
		tag := kind
		switch tag {
		case "#root", "#frag", "", "div-frag":
			tag = "div"
		}
		v = d.doc.Call("createElement", tag)
		if tag == "button" {
			// 原生 button 的默认光标是 default，可点击控件统一 pointer。
			// 之后 GX 的 cursor 样式属性（isStyleKey）仍可覆盖此默认值。
			v.Get("style").Call("setProperty", "cursor", "pointer")
		}
		// 打上稳定节点 ID，供 relatedTarget / 调试从 DOM 元素反查场景节点。
		if id != sce.NoNode {
			v.Call("setAttribute", "data-gx-id", id.String())
		}
	}
	e := &jsElem{id: d.next, nodeID: id, v: v, kind: kind, listeners: map[string]js.Func{}}
	d.elements[e.id] = e
	return e.id
}

func (d *jsDriver) Destroy(e ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return
	}
	for name, fn := range el.listeners {
		el.v.Call("removeEventListener", name, fn)
		fn.Release()
		delete(el.listeners, name)
	}
	el.v.Call("remove")
	delete(d.elements, e)
}

func (d *jsDriver) InsertBefore(parent, child, before ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	p, c := d.elements[parent], d.elements[child]
	if p == nil || c == nil {
		return
	}
	var anchor js.Value
	if before != 0 {
		if b := d.elements[before]; b != nil {
			anchor = b.v
		}
	}
	if anchor.Truthy() {
		p.v.Call("insertBefore", c.v, anchor)
	} else {
		p.v.Call("appendChild", c.v)
	}
}

// injectSelectionCSSLocked 懒注入一次全局 ::selection 规则（调用方持 d.mu）。
// 用 id 幂等，避免宿主 HTML 已内置同名规则时重复注入。
func (d *jsDriver) injectSelectionCSSLocked() {
	if d.selectionInjected {
		return
	}
	d.selectionInjected = true
	if d.doc.Call("getElementById", "gx-selection-css").Truthy() {
		return
	}
	style := d.doc.Call("createElement", "style")
	style.Call("setAttribute", "id", "gx-selection-css")
	style.Set("textContent", selectionGlobalCSS)
	head := d.doc.Get("head")
	if head.Truthy() {
		head.Call("appendChild", style)
	} else if d.doc.Get("body").Truthy() {
		d.doc.Get("body").Call("appendChild", style)
	}
}

// injectAnimationCSSLocked 懒注入一次内置 @keyframes（用 id 幂等），与 ::selection
// 规则同构。所有内置动画的关键帧集中在此，宿主零 CSS 依赖。
func (d *jsDriver) injectAnimationCSSLocked() {
	if d.animationInjected {
		return
	}
	d.animationInjected = true
	if d.doc.Call("getElementById", "gx-animation-css").Truthy() {
		return
	}
	style := d.doc.Call("createElement", "style")
	style.Call("setAttribute", "id", "gx-animation-css")
	style.Set("textContent", animationGlobalCSS)
	head := d.doc.Get("head")
	if head.Truthy() {
		head.Call("appendChild", style)
	} else if d.doc.Get("body").Truthy() {
		d.doc.Get("body").Call("appendChild", style)
	}
}

// injectKeyframesLocked 按帧名幂等注入一条自定义 @keyframes。
// 帧名由内容 hash 生成（keyframesCSSName），同一内容只注入一次。
func (d *jsDriver) injectKeyframesLocked(name, cssText string) {
	if name == "" || cssText == "" || d.injectedKeyframes[name] {
		return
	}
	d.injectedKeyframes[name] = true
	style := d.doc.Call("createElement", "style")
	style.Call("setAttribute", "id", "gx-kf-"+name)
	style.Set("textContent", cssText)
	head := d.doc.Get("head")
	if head.Truthy() {
		head.Call("appendChild", style)
	} else if d.doc.Get("body").Truthy() {
		d.doc.Get("body").Call("appendChild", style)
	}
}

// applyAnimationLocked 统一重算元素的 CSS animation（在持有 mu 时调用）。
// 自定义关键帧存在时注入 @keyframes 并用 hash 帧名；否则用内置 blink 路径。
func (d *jsDriver) applyAnimationLocked(el *jsElem) {
	var css string
	var kfName, kfCSS string
	if strings.TrimSpace(el.animFrames) != "" {
		kfName = keyframesCSSName(el.animFrames)
		kfCSS = buildKeyframesCSS(el.animFrames, kfName)
	}
	if kfName != "" && kfCSS != "" {
		d.injectKeyframesLocked(kfName, kfCSS)
		css = animationCSSWithKeyframes(el.animValue, kfName)
	} else {
		css = animationCSS(el.animValue)
		if css != "" {
			d.injectAnimationCSSLocked()
		}
	}
	if css == "" {
		el.v.Get("style").Call("removeProperty", "animation")
	} else {
		el.v.Get("style").Call("setProperty", "animation", css)
	}
}

// applyCornerShapeLocked 按 cornerContinuous 状态把缓存的 border-radius 写到元素：
// continuous 时设 corner-shape: superellipse(1.38) 并把半径放大 1.24×（官方实测
// 拟合 Apple 连续圆角）；否则移除 corner-shape、写回原半径。胶囊（百分比/≥999px）
// 不放大也不加 corner-shape（官方：capsules stay round）。调用方须持 d.mu。
func (d *jsDriver) applyCornerShapeLocked(el *jsElem) {
	style := el.v.Get("style")
	raw := strings.TrimSpace(el.radiusRaw)
	if el.cornerContinuous && !isCapsuleRadius(raw) && raw != "" {
		style.Call("setProperty", "corner-shape", "superellipse(1.38)")
		style.Call("setProperty", "border-radius", scaleRadius(raw, 1.24))
	} else {
		style.Call("removeProperty", "corner-shape")
		if raw == "" {
			style.Call("removeProperty", "border-radius")
		} else {
			style.Call("setProperty", "border-radius", raw)
		}
	}
}

func (d *jsDriver) SetAttr(e ElemID, key, value string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return
	}
	if key == "canvas-ops" {
		d.canvasOpsLocked(el, value)
		return
	}
	// ::selection 伪元素子表：CSS 伪元素无法用内联 style 直接设置，改为
	// 注入一条全局规则读取元素上的自定义属性，并把子表的 bg/color 写进
	// 这两个变量。变量缺省时全局规则的 var() 无值，浏览器保留默认选区。
	if isSelectionKey(key) {
		d.injectSelectionCSSLocked()
		bg, fg := selectionVars(value)
		style := el.v.Get("style")
		if bg == "" {
			style.Call("removeProperty", selectionVarBg)
		} else {
			style.Call("setProperty", selectionVarBg, cssValue("bg", bg))
		}
		if fg == "" {
			style.Call("removeProperty", selectionVarFg)
		} else {
			style.Call("setProperty", selectionVarFg, cssValue("color", fg))
		}
		return
	}
	// gradient-text 是三端统一的语义开关：Skia/Rust 把 bg 渐变裁到文字，
	// Web 端在此翻译成 background-clip:text + color:transparent（浏览器原生
	// 没有 shader，靠 CSS 裁切），使编辑器无需在宿主 HTML 里内联专用 CSS。
	if isGradientTextProp(key) {
		style := el.v.Get("style")
		if gradientTextEnabled(value) {
			style.Call("setProperty", "-webkit-background-clip", "text")
			style.Call("setProperty", "background-clip", "text")
			style.Call("setProperty", "color", "transparent")
		} else {
			style.Call("removeProperty", "-webkit-background-clip")
			style.Call("removeProperty", "background-clip")
			style.Call("removeProperty", "color")
		}
		return
	}
	// line-clamp 是三端统一的多行截断 prop：浏览器原生只认 -webkit-line-clamp
	// 且必须配合 display:-webkit-box + box-orient:vertical。把 GX 的 line-clamp
	// 翻译成这套 CSS（对齐 Skia/Rust 的 N 行截断语义）。
	if strings.EqualFold(key, "line-clamp") {
		style := el.v.Get("style")
		if strings.TrimSpace(value) == "" || strings.EqualFold(strings.TrimSpace(value), "none") {
			style.Call("removeProperty", "-webkit-line-clamp")
			style.Call("removeProperty", "display")
			style.Call("removeProperty", "-webkit-box-orient")
		} else {
			style.Call("setProperty", "display", "-webkit-box")
			style.Call("setProperty", "-webkit-box-orient", "vertical")
			style.Call("setProperty", "-webkit-line-clamp", value)
			style.Call("setProperty", "overflow", "hidden")
		}
		return
	}
	// corner-style=continuous 是 Apple 连续圆角（squircle）开关：Web 用 CSS
	// corner-shape: superellipse(1.38) 渐进增强，并把 border-radius 放大 1.24×
	// （官方实测拟合 Apple 曲线）。不支持 corner-shape 的浏览器忽略该声明、
	// 仅保留 1.24× 的圆角——但按官方建议，应只在 @supports 下放大；这里做不到
	// 内联 @supports，故用 style 属性直接写，退化时是略大的圆角而非破裂。
	// 与 border-radius 到达顺序不定，缓存后统一重算。
	if strings.EqualFold(key, "corner-style") {
		el.cornerContinuous = strings.EqualFold(strings.TrimSpace(value), "continuous")
		d.applyCornerShapeLocked(el)
		return
	}
	// border-radius 缓存原值：continuous 时写 1.24×，普通时写原值。
	if strings.EqualFold(key, "border-radius") {
		el.radiusRaw = value
		d.applyCornerShapeLocked(el)
		return
	}
	// animation / animation-keyframes 是三端统一的声明式动画 prop：二者到达顺序
	// 不定，缓存后统一重算。animation-keyframes 非空时按内容 hash 注入自定义
	// @keyframes，用帧名组合 animation；否则走内置 blink 路径。
	if strings.EqualFold(key, "animation") || strings.EqualFold(key, "animation-keyframes") {
		if strings.EqualFold(key, "animation") {
			el.animValue = value
		} else {
			el.animFrames = value
		}
		d.applyAnimationLocked(el)
		return
	}
	// scroll-top / scroll-left 是元素滚动位置（el.scrollTop），不是 CSS 属性。
	// 此前被当 style.setProperty("scrollTop") 写入——setProperty 只认 CSS 属性名，
	// 静默无效，虚拟列表滚轮/受控滚动在 web 端从未生效过。
	if key == "scroll-top" || key == "scroll-left" {
		if value == "" {
			return
		}
		if f, err := strconv.ParseFloat(strings.TrimSpace(strings.TrimSuffix(value, "px")), 64); err == nil {
			el.v.Set(cssName(key), f)
		}
		return
	}
	// RN 拆分阴影：五属性到达顺序不定，缓存后统一合成 box-shadow（对齐 animation 模式）。
	// 与 Skia/Rust 同口径，无显式 box-shadow 时由拆分属性生成阴影。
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
		style := el.v.Get("style")
		if css := rnShadowCSS(el.shColor, el.shOX, el.shOY, el.shOpacity, el.shRadius); css != "" {
			style.Call("setProperty", "box-shadow", css)
		} else {
			style.Call("removeProperty", "box-shadow")
		}
		return
	}
	// RN paddingHorizontal/paddingVertical：CSS 无此属性，展开成逐边键 setting
	// （与 mem 驱动同构；逐边键走下面的通用 isStyleKey 分支）。
	if edges := expandRNPaddingShorthand(key, value); edges != nil {
		style := el.v.Get("style")
		for _, kv := range edges {
			if kv[1] == "" {
				style.Call("removeProperty", cssName(kv[0]))
			} else {
				style.Call("setProperty", cssName(kv[0]), cssValue(kv[0], kv[1]))
			}
		}
		return
	}
	if isStyleKey(key) && !strings.HasPrefix(key, "&:") && !strings.HasPrefix(key, "$:") {
		if strings.EqualFold(key, "box-shadow") {
			el.explicitShadow = value != ""
		}
		style := el.v.Get("style")
		if value == "" {
			style.Call("removeProperty", cssName(key))
			style.Call("removeProperty", "background-image") // bg 渐变可能走此键
		} else {
			// GX 场景树用 flex-direction / gap / align-items 声明布局——Skia 端由
			// 布局引擎直接消费；浏览器端这些 CSS 属性只在 display:flex 容器上生效。
			// 因此任何 flex 意图属性出现时，同步把容器切成 flex，保持两端布局一致。
			// 注意只在有值时设置，清属性不反向删除 display（避免误伤宿主自己的布局）。
			if isFlexLayoutKey(key) {
				style.Call("setProperty", "display", "flex")
				// GX 三端约定：flex 容器默认主轴 column（Skia 零值 / Rust
				// unwrap_or("column")）。浏览器初始值 row，未显式声明时补齐。
				if flexDefaultColumn(key, style.Call("getPropertyValue", "flex-direction").String()) {
					style.Call("setProperty", "flex-direction", "column")
				}
			}
			style.Call("setProperty", styleTargetProp(key, value), cssValue(key, value))
		}
		return
	}
	if strings.HasPrefix(key, "&:") || strings.HasPrefix(key, "$:") {
		return // 伪状态子表由 CSS 类承载，见 applyPseudo
	}
	if value == "" {
		el.v.Call("removeAttribute", key)
	} else {
		el.v.Call("setAttribute", key, value)
	}
}

func (d *jsDriver) RemoveAttr(e ElemID, key string) { d.SetAttr(e, key, "") }

func (d *jsDriver) SetText(e ElemID, text string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.v.Set("textContent", text)
	}
}

// SetRichText 一次 innerHTML 写入着色片段。 syscall/js 的每次跨边界调用都昂贵，
// 富文本把一行的 N 个 token 从 N 次 textContent/setAttribute 合并为 1 次 innerHTML。
func (d *jsDriver) SetRichText(e ElemID, richHTML string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.v.Set("innerHTML", richHTML)
	}
}

func (d *jsDriver) Listen(e ElemID, event string, cb func(FiredEvent)) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return
	}
	if old := el.listeners[event]; old.Truthy() {
		el.v.Call("removeEventListener", event, old)
		old.Release()
	}
	fn := js.FuncOf(func(this js.Value, args []js.Value) any {
		ev := mapFiredEvent(event, el.nodeID, args, d.doc)
		cb(ev)
		return nil
	})
	el.listeners[event] = fn
	d.funcs = append(d.funcs, fn)
	el.v.Call("addEventListener", event, fn)
}

// ListenGlobal 在 window/document 上注册全局事件。resize/scroll 及文档生命周期
// 事件（visibilitychange/load/unload/pageshow/pagehide/error 等）都走这里。
// 回调补齐 width/height/scrollTop/scrollLeft/visibilityState 等字段后交给后端回投。
func (d *jsDriver) ListenGlobal(name string, cb func(FiredEvent)) {
	d.mu.Lock()
	defer d.mu.Unlock()
	fn := js.FuncOf(func(this js.Value, args []js.Value) any {
		ev := FiredEvent{Name: name, NodeID: 0}
		// resize：从 window 读视口尺寸；scroll：从 documentElement 读偏移。
		if name == "resize" {
			if t := d.win.Get("innerWidth"); t.Truthy() {
				ev.Width = t.Float()
			}
			if t := d.win.Get("innerHeight"); t.Truthy() {
				ev.Height = t.Float()
			}
		} else if name == "scroll" {
			if de := d.doc.Get("documentElement"); de.Truthy() {
				if t := de.Get("scrollTop"); t.Truthy() {
					ev.ScrollTop = t.Float()
				}
				if t := de.Get("scrollLeft"); t.Truthy() {
					ev.ScrollLeft = t.Float()
				}
			}
		}
		// visibilitychange：从 document 读可见性状态。
		if name == "visibilitychange" || name == "visibilityChange" {
			if t := d.doc.Get("visibilityState"); t.Truthy() {
				ev.VisibilityState = t.String()
			}
		}
		// pageshow/pagehide：bfcache 持久态。
		if name == "pageshow" || name == "pagehide" || name == "pageShow" || name == "pageHide" {
			if len(args) > 0 && args[0].Get("persisted").Truthy() {
				ev.Persisted = true
			}
		}
		if len(args) > 0 && args[0].Truthy() {
			ev.Raw = args[0]
		}
		cb(ev)
		return nil
	})
	d.funcs = append(d.funcs, fn)
	// visibilitychange 只有 document 会触发，其余挂在 window（window 也能收到冒泡的
	// load/error，但 visibilitychange 必须挂 document）。
	target := d.win
	if name == "visibilitychange" || name == "visibilityChange" {
		target = d.doc
	}
	target.Call("addEventListener", name, fn)
}

func (d *jsDriver) Focus(e ElemID) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el != nil {
		el.v.Call("focus")
	}
}

func (d *jsDriver) Rect(e ElemID) (x, y, w, h float32, ok bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	if el := d.elements[e]; el == nil {
		return 0, 0, 0, 0, false
	} else {
		r := el.v.Call("getBoundingClientRect")
		return float32(r.Get("x").Float()), float32(r.Get("y").Float()),
			float32(r.Get("width").Float()), float32(r.Get("height").Float()), true
	}
}

func (d *jsDriver) ComputedStyle(e ElemID, state string) map[string]string {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return map[string]string{}
	}
	// 伪状态在 DOM 侧用内联样式临时叠加，取完即恢复（同步，不产生可见闪烁）。
	var restore []func()
	if state != "" {
		restore = applyPseudo(el.v, state, d.win)
	}
	cs := d.win.Call("getComputedStyle", el.v)
	out := map[string]string{}
	for _, k := range sce.StylePropNames {
		prop := cssName(k)
		v := cs.Call("getPropertyValue", prop).String()
		if v != "" {
			out[k] = v
		}
	}
	for _, f := range restore {
		f()
	}
	return out
}

func (d *jsDriver) CanvasOps(e ElemID, opsJSON string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return
	}
	d.canvasOpsLocked(el, opsJSON)
}

func (d *jsDriver) canvasOpsLocked(el *jsElem, opsJSON string) {
	if !el.canvasCtx.Truthy() {
		el.canvasCtx = el.v.Call("getContext", "2d")
	}
	ctx := el.canvasCtx
	if !ctx.Truthy() {
		return
	}
	ops := canvas.Decode(opsJSON)
	// 重置画布尺寸：优先取布局盒（元素已插入 DOM 时准确）；首次建树时
	// CanvasOps 早于 InsertBefore，clientWidth=0，此时回退到 style 里的
	// width/height（GX 组件写入的 CSS 值），否则 bitmap 停留在默认 300×150，
	// 而 CSS 只有 15px，图标被压到亚像素几乎不可见。
	w := el.v.Get("clientWidth").Float()
	h := el.v.Get("clientHeight").Float()
	if w <= 0 || h <= 0 {
		w = cssPixel(el.v.Get("style").Get("width").String())
		h = cssPixel(el.v.Get("style").Get("height").String())
	}
	if w > 0 && h > 0 {
		el.v.Set("width", int(w))
		el.v.Set("height", int(h))
	}
	ctx.Call("clearRect", 0, 0, w, h)
	for _, op := range ops {
		drawOp(ctx, op)
	}
}

// cssPixel 从 CSS 长度值解析出像素数（"15px" → 15）；非长度返回 0。
func cssPixel(s string) float64 {
	s = strings.TrimSpace(strings.TrimSuffix(strings.TrimSuffix(s, "px"), "PX"))
	f, err := strconv.ParseFloat(s, 64)
	if err != nil {
		return 0
	}
	return f
}

// Root 返回挂载容器（供外部直接操作，如设置 body 样式）。
func (d *jsDriver) Root() js.Value { return d.root }

// Close 释放所有事件回调，避免泄漏。
func (d *jsDriver) Close() {
	d.mu.Lock()
	defer d.mu.Unlock()
	for _, el := range d.elements {
		for name, fn := range el.listeners {
			el.v.Call("removeEventListener", name, fn)
			fn.Release()
			delete(el.listeners, name)
		}
	}
	d.elements = map[ElemID]*jsElem{}
}

// ---- DOM 事件 → FiredEvent 映射 ----

func mapFiredEvent(name string, id sce.NodeID, args []js.Value, doc js.Value) FiredEvent {
	ev := FiredEvent{Name: name, NodeID: id}
	if len(args) > 0 && args[0].Truthy() {
		e := args[0]
		if t := e.Get("clientX"); t.Truthy() {
			ev.X = t.Float()
		}
		if t := e.Get("clientY"); t.Truthy() {
			ev.Y = t.Float()
		}
		if t := e.Get("button"); t.Truthy() {
			ev.Button = t.Int()
		}
		if t := e.Get("key"); t.Truthy() {
			ev.Key = t.String()
		}
		ev.Mods = readMods(e)
		// 键盘：物理键码与长按重复。
		if t := e.Get("code"); t.Truthy() {
			ev.Code = t.String()
		}
		ev.Repeat = e.Get("repeat").Truthy()
		// 鼠标：连击计数、按键位掩码、相关目标。
		if t := e.Get("detail"); t.Truthy() {
			ev.Detail = t.Int()
		}
		if t := e.Get("buttons"); t.Truthy() {
			ev.Buttons = t.Int()
		}
		if t := e.Get("relatedTarget"); t.Truthy() {
			ev.RelatedTarget = nodeIDOfTarget(t)
		}
		// 滚轮：deltaX/deltaY/deltaMode。
		if t := e.Get("deltaX"); t.Truthy() {
			ev.DeltaX = t.Float()
		}
		if t := e.Get("deltaY"); t.Truthy() {
			ev.DeltaY = t.Float()
		}
		if t := e.Get("deltaMode"); t.Truthy() {
			ev.DeltaMode = t.Int()
		}
		// 指针：ID / 类型 / 压力 / 主指针。
		if t := e.Get("pointerId"); t.Truthy() {
			ev.PointerID = t.Int()
		}
		if t := e.Get("pointerType"); t.Truthy() {
			ev.PointerType = t.String()
		}
		if t := e.Get("pressure"); t.Truthy() {
			ev.Pressure = t.Float()
		}
		ev.IsPrimary = e.Get("isPrimary").Truthy()
		// 输入类型与插入文本。
		if t := e.Get("inputType"); t.Truthy() {
			ev.InputType = t.String()
		}
		if t := e.Get("data"); t.Truthy() {
			ev.Data = t.String()
		}
		// 全量事件扩展字段。
		// 拖放：dataTransfer 序列化为 JSON 字符串（getData("text/plain")）。
		if t := e.Get("dataTransfer"); t.Truthy() {
			if text := t.Call("getData", "text/plain"); text.Truthy() {
				ev.DataTransfer = text.String()
			}
		}
		// 剪贴板：clipboardData.getData("text/plain")。
		if t := e.Get("clipboardData"); t.Truthy() {
			if text := t.Call("getData", "text/plain"); text.Truthy() {
				ev.ClipboardData = text.String()
			}
		}
		// 动画 / 过渡：animationName / propertyName / elapsedTime / pseudoElement。
		if t := e.Get("animationName"); t.Truthy() {
			ev.AnimationName = t.String()
		}
		if t := e.Get("propertyName"); t.Truthy() {
			ev.PropertyName = t.String()
		}
		if t := e.Get("elapsedTime"); t.Truthy() {
			ev.ElapsedTime = t.Float()
		}
		if t := e.Get("pseudoElement"); t.Truthy() {
			ev.PseudoElement = t.String()
		}
		// 合成输入：composition 事件用 data 承载正在组合的文本。
		if sce.NormalizeEventName(name).Is(sce.EvCompositionStart) ||
			sce.NormalizeEventName(name).Is(sce.EvCompositionUpdate) ||
			sce.NormalizeEventName(name).Is(sce.EvCompositionEnd) {
			if t := e.Get("data"); t.Truthy() {
				ev.CompositionData = t.String()
			}
		}
		// 可见性 / 页面持久态。
		if t := e.Get("visibilityState"); t.Truthy() {
			ev.VisibilityState = t.String()
		}
		ev.Persisted = e.Get("persisted").Truthy()
		// 媒体：currentTime / duration / volume / muted（来自事件 target）。
		if t := e.Get("target"); t.Truthy() {
			if cur := t.Get("currentTime"); cur.Truthy() {
				ev.CurrentTime = cur.Float()
			}
			if dur := t.Get("duration"); dur.Truthy() {
				ev.Duration = dur.Float()
			}
			if vol := t.Get("volume"); vol.Truthy() {
				ev.Volume = vol.Float()
			}
			ev.Muted = t.Get("muted").Truthy()
		}
		// 触摸：touches / changedTouches（TouchList → []TouchPoint）。
		if t := e.Get("touches"); t.Truthy() {
			ev.Touches = readTouches(t)
		}
		if t := e.Get("changedTouches"); t.Truthy() {
			ev.ChangedTouches = readTouches(t)
		}
		target := e.Get("target")
		if target.Truthy() {
			if t := target.Get("value"); t.Truthy() {
				ev.Value = t.String()
			}
			// checkbox/radio 选中态。
			if t := target.Get("checked"); t.Truthy() {
				ev.Checked = t.Bool()
			}
			// scroll：从滚动目标（元素或 document）读偏移。
			if t := target.Get("scrollTop"); t.Truthy() {
				ev.ScrollTop = t.Float()
			}
			if t := target.Get("scrollLeft"); t.Truthy() {
				ev.ScrollLeft = t.Float()
			}
			// resize：window 事件 target 为 window，读新视口尺寸。
			if t := target.Get("innerWidth"); t.Truthy() {
				ev.Width = t.Float()
			}
			if t := target.Get("innerHeight"); t.Truthy() {
				ev.Height = t.Float()
			}
		}
		ev.Raw = e
	}
	return ev
}

// nodeIDOfTarget 从 DOM target（或其最近的 [data-gx-id] 祖先）读出 gx 节点 ID 字符串。
// 未标注时返回空串——relatedTarget 属于可选字段，缺失不报错。
func nodeIDOfTarget(t js.Value) string {
	if !t.Truthy() {
		return ""
	}
	cur := t
	for i := 0; i < 6 && cur.Truthy(); i++ {
		if id := cur.Get("dataset").Get("gxId"); id.Truthy() {
			return id.String()
		}
		if id := cur.Get("getAttribute"); id.Truthy() {
			v := cur.Call("getAttribute", "data-gx-id")
			if v.Truthy() {
				return v.String()
			}
		}
		cur = cur.Get("parentElement")
	}
	return ""
}

// readTouches 把浏览器 TouchList 转成统一的 []sce.TouchPoint。
func readTouches(list js.Value) []sce.TouchPoint {
	n := list.Get("length").Int()
	if n <= 0 {
		return nil
	}
	out := make([]sce.TouchPoint, 0, n)
	for i := 0; i < n; i++ {
		t := list.Call("item", i)
		if !t.Truthy() {
			continue
		}
		p := sce.TouchPoint{}
		if v := t.Get("identifier"); v.Truthy() {
			p.ID = v.Float()
		}
		if v := t.Get("clientX"); v.Truthy() {
			p.X = v.Float()
		}
		if v := t.Get("clientY"); v.Truthy() {
			p.Y = v.Float()
		}
		if v := t.Get("pageX"); v.Truthy() {
			p.PageX = v.Float()
		}
		if v := t.Get("pageY"); v.Truthy() {
			p.PageY = v.Float()
		}
		if v := t.Get("radiusX"); v.Truthy() {
			p.RadiusX = v.Float()
		}
		if v := t.Get("radiusY"); v.Truthy() {
			p.RadiusY = v.Float()
		}
		if v := t.Get("force"); v.Truthy() {
			p.Force = v.Float()
		}
		if v := t.Get("target"); v.Truthy() {
			p.TargetID = nodeIDOfTarget(v)
		}
		out = append(out, p)
	}
	return out
}

func readMods(e js.Value) uint8 {
	var m uint8
	if e.Get("shiftKey").Truthy() {
		m |= 1
	}
	if e.Get("ctrlKey").Truthy() {
		m |= 2
	}
	if e.Get("altKey").Truthy() {
		m |= 4
	}
	if e.Get("metaKey").Truthy() {
		m |= 8
	}
	return m
}

// ---- canvas 指令绘制（与 Skia/Rust 后端同协议） ----

func drawOp(ctx js.Value, op canvas.Op) {
	switch op.Kind {
	case canvas.OpRect:
		if op.Fill != "" {
			ctx.Set("fillStyle", op.Fill)
			if op.Radius > 0 {
				roundRect(ctx, op.X, op.Y, op.W, op.H, op.Radius)
				ctx.Call("fill")
			} else {
				ctx.Call("fillRect", op.X, op.Y, op.W, op.H)
			}
		}
		if op.Stroke != "" {
			ctx.Set("strokeStyle", op.Stroke)
			ctx.Set("lineWidth", op.StrokeWidth)
			// 圆角矩形描边必须走 roundRect 路径：strokeRect 画的是直角矩形，
			// 会丢掉 op.Radius。内置图标 photo/mail/lock 的 rect 全是
			// fill="" + stroke=currentColor + rx，Web 端因此画出直角而
			// Skia/Rust 画出圆角（图标视觉不一致）。与 fill 分支同口径。
			if op.Radius > 0 {
				roundRect(ctx, op.X, op.Y, op.W, op.H, op.Radius)
				ctx.Call("stroke")
			} else {
				ctx.Call("strokeRect", op.X, op.Y, op.W, op.H)
			}
		}
	case canvas.OpCircle:
		ctx.Call("beginPath")
		ctx.Call("arc", op.CX, op.CY, op.R, 0, 6.283185307179586)
		if op.Fill != "" {
			ctx.Set("fillStyle", op.Fill)
			ctx.Call("fill")
		}
		if op.Stroke != "" {
			ctx.Set("strokeStyle", op.Stroke)
			ctx.Set("lineWidth", op.StrokeWidth)
			ctx.Call("stroke")
		}
	case canvas.OpLine:
		ctx.Call("beginPath")
		ctx.Call("moveTo", op.X1, op.Y1)
		ctx.Call("lineTo", op.X2, op.Y2)
		if op.Stroke != "" {
			ctx.Set("strokeStyle", op.Stroke)
			ctx.Set("lineWidth", op.StrokeWidth)
			ctx.Call("stroke")
		}
	case canvas.OpPath:
		ctx.Call("beginPath")
		applyPath(ctx, op.D)
		if op.Fill != "" {
			ctx.Set("fillStyle", op.Fill)
			ctx.Call("fill")
		}
		if op.Stroke != "" {
			ctx.Set("strokeStyle", op.Stroke)
			ctx.Set("lineWidth", op.StrokeWidth)
			ctx.Call("stroke")
		}
	case canvas.OpClear:
		// BUG-2：局部擦除。Web 每帧先全清再重放，重放到此处时只擦该矩形，
		// 后续指令继续绘制——与 ctx.clearRect 立即模式语义一致。
		ctx.Call("clearRect", op.X, op.Y, op.W, op.H)
	}
}

// ---- v2 位图命令流（命令式 getContext）----

// jsCanvasSink 把 CanvasSink 的绘制原语落到真实 2D context。
// 与 v2Sink（测试）实现同一接口，共享 applyCanvasV2 的游标/变换/擦除逻辑。
type jsCanvasSink struct {
	ctx js.Value
}

func (s *jsCanvasSink) SetTransform(a, b, c, d, e, f float32) {
	s.ctx.Call("setTransform", a, b, c, d, e, f)
}
func (s *jsCanvasSink) SetAlpha(a float32) {
	s.ctx.Set("globalAlpha", a)
}
func (s *jsCanvasSink) SetComposite(mode string) {
	if mode == "" {
		mode = "source-over"
	}
	s.ctx.Set("globalCompositeOperation", mode)
}
func (s *jsCanvasSink) ClearRect(x, y, w, h float32) {
	s.ctx.Call("clearRect", x, y, w, h)
}
func (s *jsCanvasSink) FillRect(x, y, w, h, radius float32, fill string) {
	if fill == "" {
		return
	}
	s.ctx.Set("fillStyle", fill)
	if radius > 0 {
		roundRect(s.ctx, x, y, w, h, radius)
		s.ctx.Call("fill")
	} else {
		s.ctx.Call("fillRect", x, y, w, h)
	}
}
func (s *jsCanvasSink) StrokeRect(x, y, w, h, radius float32, stroke string, lineWidth float32) {
	if stroke == "" {
		return
	}
	s.ctx.Set("strokeStyle", stroke)
	s.ctx.Set("lineWidth", lineWidth)
	if radius > 0 {
		roundRect(s.ctx, x, y, w, h, radius)
		s.ctx.Call("stroke")
	} else {
		s.ctx.Call("strokeRect", x, y, w, h)
	}
}
func (s *jsCanvasSink) FillPath(d, fill string) {
	s.ctx.Call("beginPath")
	applyPath(s.ctx, d)
	if fill != "" {
		s.ctx.Set("fillStyle", fill)
		s.ctx.Call("fill")
	}
}
func (s *jsCanvasSink) StrokePath(d, stroke string, lineWidth float32) {
	s.ctx.Call("beginPath")
	applyPath(s.ctx, d)
	if stroke != "" {
		s.ctx.Set("strokeStyle", stroke)
		s.ctx.Set("lineWidth", lineWidth)
		s.ctx.Call("stroke")
	}
}

// CanvasCmds 接收 v2 位图命令流（JSON），在持久画布上按游标增量执行。
// 与 CanvasOps（v1 全量重放）互斥：命令式 canvas 走这里，静态矢量走 CanvasOps。
// VideoControl 对真实 <video> 元素执行播放控制。play() 在浏览器可能因自动播放
// 策略返回 rejected Promise，用 .catch(()=>{}) 吞掉，避免未捕获异常。
func (d *jsDriver) VideoControl(e ElemID, op, value string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "video") {
		return
	}
	v := el.v
	switch op {
	case videoControlPlay:
		p := v.Call("play")
		if p.Truthy() && p.Type() == js.TypeObject {
			if !d.playCatchReady {
				d.playCatch = js.FuncOf(func(this js.Value, args []js.Value) any { return nil })
				d.playCatchReady = true
			}
			p.Call("catch", d.playCatch)
		}
	case videoControlPause:
		v.Call("pause")
	case videoControlLoad:
		v.Call("load")
	case videoControlSeek:
		f, _ := strconv.ParseFloat(value, 64)
		if f > 0 {
			v.Set("currentTime", f)
		}
	case videoControlMuted:
		v.Set("muted", value == "true" || value == "1")
	case videoControlLoop:
		v.Set("loop", value == "true" || value == "1")
	case videoControlRate:
		f, _ := strconv.ParseFloat(value, 64)
		if f > 0 {
			v.Set("playbackRate", f)
		}
	case videoControlVolume:
		f, _ := strconv.ParseFloat(value, 64)
		if f >= 0 && f <= 1 {
			v.Set("volume", f)
		}
	}
}

// VideoState 读真实 <video> 元素的播放状态。
func (d *jsDriver) VideoState(e ElemID) (VideoStateData, bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "video") {
		return VideoStateData{}, false
	}
	v := el.v
	dur := v.Get("duration")
	duration := 0.0
	if dur.Type() == js.TypeNumber {
		duration = dur.Float() // NaN（元数据未就绪）时保持 0
	}
	return VideoStateData{
		CurrentTime:  v.Get("currentTime").Float(),
		Duration:     duration,
		Volume:       v.Get("volume").Float(),
		PlaybackRate: v.Get("playbackRate").Float(),
		Paused:       v.Get("paused").Bool(),
		Ended:        v.Get("ended").Bool(),
		Muted:        v.Get("muted").Bool(),
		Loop:         v.Get("loop").Bool(),
	}, true
}

// AudioControl 对真实 <audio> 元素执行播放控制。与 video 同构：play() 的
// Promise 用共享的 catch 吞掉，避免自动播放策略导致的未捕获异常。
func (d *jsDriver) AudioControl(e ElemID, op, value string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "audio") {
		return
	}
	v := el.v
	switch op {
	case audioControlPlay:
		p := v.Call("play")
		if p.Truthy() && p.Type() == js.TypeObject {
			if !d.playCatchReady {
				d.playCatch = js.FuncOf(func(this js.Value, args []js.Value) any { return nil })
				d.playCatchReady = true
			}
			p.Call("catch", d.playCatch)
		}
	case audioControlPause:
		v.Call("pause")
	case audioControlLoad:
		v.Call("load")
	case audioControlSeek:
		f, _ := strconv.ParseFloat(value, 64)
		if f >= 0 {
			v.Set("currentTime", f)
		}
	case audioControlMuted:
		v.Set("muted", value == "true" || value == "1")
	case audioControlLoop:
		v.Set("loop", value == "true" || value == "1")
	case audioControlRate:
		f, _ := strconv.ParseFloat(value, 64)
		if f > 0 {
			v.Set("playbackRate", f)
		}
	case audioControlVolume:
		f, _ := strconv.ParseFloat(value, 64)
		if f >= 0 && f <= 1 {
			v.Set("volume", f)
		}
	}
}

// AudioState 读真实 <audio> 元素的播放状态。
func (d *jsDriver) AudioState(e ElemID) (AudioStateData, bool) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil || !strings.EqualFold(el.kind, "audio") {
		return AudioStateData{}, false
	}
	v := el.v
	dur := v.Get("duration")
	duration := 0.0
	if dur.Type() == js.TypeNumber {
		duration = dur.Float() // NaN（元数据未就绪）时保持 0
	}
	return AudioStateData{
		CurrentTime:  v.Get("currentTime").Float(),
		Duration:     duration,
		Volume:       v.Get("volume").Float(),
		PlaybackRate: v.Get("playbackRate").Float(),
		Paused:       v.Get("paused").Bool(),
		Ended:        v.Get("ended").Bool(),
		Muted:        v.Get("muted").Bool(),
		Loop:         v.Get("loop").Bool(),
	}, true
}

func (d *jsDriver) CanvasCmds(e ElemID, cmdsJSON string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	el := d.elements[e]
	if el == nil {
		return
	}
	if !el.canvasCtx.Truthy() {
		el.canvasCtx = el.v.Call("getContext", "2d")
	}
	ctx := el.canvasCtx
	if !ctx.Truthy() {
		return
	}
	cmds := canvas.DecodeBitmap(cmdsJSON)
	// 设置画布尺寸（设置 width/height 会清屏，仅在尺寸变化时做，避免误清持久像素）。
	w := el.v.Get("clientWidth").Float()
	h := el.v.Get("clientHeight").Float()
	if w <= 0 || h <= 0 {
		w = cssPixel(el.v.Get("style").Get("width").String())
		h = cssPixel(el.v.Get("style").Get("height").String())
	}
	wi, hi := int(w), int(h)
	if wi > 0 && hi > 0 && (wi != int(el.v.Get("width").Float()) || hi != int(el.v.Get("height").Float())) {
		el.v.Set("width", wi)
		el.v.Set("height", hi)
	}
	if el.canvasSink == nil {
		el.canvasSink = &jsCanvasSink{ctx: ctx}
	}
	applyCanvasV2(&el.canvasV2, cmds, wi, hi, el.canvasSink)
	// 每条命令自带状态快照；绘制完复位到默认状态，避免影响 v1 静态绘制或后续 DOM。
	ctx.Call("setTransform", 1, 0, 0, 1, 0, 0)
	ctx.Set("globalAlpha", 1)
	ctx.Set("globalCompositeOperation", "source-over")
}

func roundRect(ctx js.Value, x, y, w, h, r float32) {
	ctx.Call("beginPath")
	ctx.Call("moveTo", x+r, y)
	ctx.Call("lineTo", x+w-r, y)
	ctx.Call("quadraticCurveTo", x+w, y, x+w, y+r)
	ctx.Call("lineTo", x+w, y+h-r)
	ctx.Call("quadraticCurveTo", x+w, y+h, x+w-r, y+h)
	ctx.Call("lineTo", x+r, y+h)
	ctx.Call("quadraticCurveTo", x, y+h, x, y+h-r)
	ctx.Call("lineTo", x, y+r)
	ctx.Call("quadraticCurveTo", x, y, x+r, y)
	ctx.Call("closePath")
}

// applyPath 解析 SVG path 子集 M/L/H/V/C/Q/Z，与 Rust 后端 SVG 子集一致。
// H/V 是相对当前点的水平/垂直线，需跟踪 lastX/lastY。
func applyPath(ctx js.Value, d string) {
	// SVG path 允许命令字母与数字粘连（如 "M4.375 2.5 L12.5"），不能只按
	// 空白分词——否则 cmd 变成 "M4.375"，switch 匹配不到任何命令，整条路径
	// 被静默忽略（表现为图标 canvas 全空）。这里逐字符切分：命令字母单独成
	// token，数字（含小数/指数/正负号）单独成 token，逗号与空白视作分隔符。
	tokens := tokenizePath(d)
	i := 0
	num := func() float64 {
		if i >= len(tokens) {
			return 0
		}
		f, _ := strconv.ParseFloat(tokens[i], 64)
		i++
		return f
	}
	var lastX, lastY float64
	for i < len(tokens) {
		cmd := tokens[i]
		i++
		switch cmd {
		case "M", "m":
			lastX, lastY = num(), num()
			ctx.Call("moveTo", lastX, lastY)
		case "L", "l":
			lastX, lastY = num(), num()
			ctx.Call("lineTo", lastX, lastY)
		case "H", "h":
			lastX = num()
			ctx.Call("lineTo", lastX, lastY)
		case "V", "v":
			lastY = num()
			ctx.Call("lineTo", lastX, lastY)
		case "C", "c":
			x1, y1, x2, y2, x, y := num(), num(), num(), num(), num(), num()
			ctx.Call("bezierCurveTo", x1, y1, x2, y2, x, y)
			lastX, lastY = x, y
		case "S", "s":
			x2, y2, x, y := num(), num(), num(), num()
			ctx.Call("bezierCurveTo", lastX, lastY, x2, y2, x, y)
			lastX, lastY = x, y
		case "Q", "q":
			cx, cy, x, y := num(), num(), num(), num()
			ctx.Call("quadraticCurveTo", cx, cy, x, y)
			lastX, lastY = x, y
		case "T", "t":
			x, y := num(), num()
			ctx.Call("quadraticCurveTo", lastX, lastY, x, y)
			lastX, lastY = x, y
		case "A", "a":
			rx, ry, rot, large, sweep, x, y := num(), num(), num(), num(), num(), num(), num()
			endAngle := 0.0
			if sweep != 0 {
				endAngle = 6.283185307179586
			}
			ctx.Call("ellipse", lastX, lastY, rx, ry, rot*3.141592653589793/180, 0, endAngle, large != 0)
			lastX, lastY = x, y
		case "Z", "z":
			ctx.Call("closePath")
		}
	}
}

// applyPseudo 为 getComputedStyle(state) 的伪状态请求返回恢复闭包。
//
// 真实 CSS 伪类（:hover/:focus/...）由浏览器在 getComputedStyle 时自动计算；
// 但 JS 的 getComputedStyle 不接受「指定伪状态参数」——它读的是元素当前实际状态。
// 因此这里用 element.matches(sel) 检测伪状态是否命中：命中则无需改动（浏览器已
// 反映），未命中则读取浏览器为该伪类注册的 CSS 变量（若业务用 CSS 伪类声明）。
// 当前实现不修改 DOM，返回 nil 恢复列表——伪状态权威值来自 CSS，非内联。
func applyPseudo(_ js.Value, _ string, _ js.Value) []func() {
	return nil
}

// ProbeRAF 诊断 RAF 投递链状态：scheduled=是否已注册浏览器回调、
// queueLen=排队未执行的任务数。scheduled=true 且 queueLen>0 说明浏览器
// 没有回调 rafOnce（投递链断在浏览器侧）；scheduled=false 且 queueLen>0
// 说明注册被复位但队列未消费（异常路径）。
// 方法体引用 jsDriver（仅 js/wasm 构建存在），因此必须定义在本文件而非
// window.go——否则 native（memDriver）构建因找不到该类型而编译失败。
func (w *Window) ProbeRAF() map[string]any {
	d, ok := w.driver.(*jsDriver)
	if !ok {
		return nil
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	return map[string]any{
		"scheduled": d.rafScheduled,
		"queueLen":  len(d.rafQueue),
	}
}
