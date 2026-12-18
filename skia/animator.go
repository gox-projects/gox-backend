package skia

import (
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"time"
)

// Animator 是 Skia 后端的 transition 插值引擎，语义与 Rust 端 style.rs::Animator 对齐。
// 它按节点稳定 ID 记录每个属性的动画状态；渲染时对比目标 props 与上次目标，
// 目标变化则从当前插值值起新动画，在 duration 内用缓动函数插值。
//
// 工作方式：apply(root, now) 临时覆盖场景树中在动画属性的值，返回一个 restore
// 函数——调用方绘制完本帧后调用它恢复原始 props，避免污染 host 场景树。
type Animator struct {
	anims   map[animKey]*animState
	targets map[animKey]float64
	colorTg map[animKey]uint32
	curNum  map[animKey]float64
	curCol  map[animKey]uint32

	// 动画事件（transition*/animation* 族）：apply 时累积，调用方每帧 take 后
	// 经 Window.FireEvent 派发到 on* handler（与 Rust 端 style::Animator 同构）。
	events []AnimEvent
	// 声明式 animation 的 start 跟踪：key=节点 id + 动画名，值=动画是否已结束。
	animStarted map[string]bool
}

// AnimEvent 是 Skia 后端的动画合成事件。Node 为目标节点（供 FireEvent 定位），
// 其余字段与 scene.EventField* / Rust AnimEvent 对齐。
type AnimEvent struct {
	Node     *scene.Node
	Kind     string // "transition" / "animation"
	Native   string // "onTransitionStart" 等
	Property string // transition 属性名
	Name     string // animation 名
	Elapsed  float64
	Pseudo   string
}

type animKey struct {
	nodeID   scene.NodeID
	property string
}

type animState struct {
	from, to float64
	start    time.Time
	duration time.Duration
	easing   easing
	// spring 物理运动状态。非 nil 时走 Core 统一物理弹簧采样（可打断、速度连续），
	// duration/easing 被忽略。alpha/channel 归一化到 0..1 后复用同一运动。
	springMotion *scene.SpringMotion
	// 颜色动画：from/to 为 ARGB，数值插值字段忽略
	color    bool
	fromARGB uint32
	toARGB   uint32
	// 事件定位信息（供动画结束时发 onTransitionEnd）
	node     *scene.Node
	property string
}

func NewAnimator() *Animator {
	return &Animator{
		anims:       make(map[animKey]*animState),
		targets:     make(map[animKey]float64),
		colorTg:     make(map[animKey]uint32),
		curNum:      make(map[animKey]float64),
		curCol:      make(map[animKey]uint32),
		animStarted: make(map[string]bool),
	}
}

// TakeEvents 取走本帧累积的动画事件，取后清空（避免重复派发）。
func (a *Animator) TakeEvents() []AnimEvent {
	if a == nil {
		return nil
	}
	out := a.events
	a.events = nil
	return out
}

// ScanAnimationEvents 扫描树中声明式 animation（无状态周期动画），首次采样到
// 发 onAnimationStart、有限次数跑完发 onAnimationEnd。用 animStarted 跨帧跟踪。
// 与 applyAnimations 独立——后者只采样 opacity，这里只产事件。
func (a *Animator) ScanAnimationEvents(root *scene.Node, now time.Time) {
	if a == nil || root == nil {
		return
	}
	var visit func(*scene.Node)
	visit = func(n *scene.Node) {
		if n == nil {
			return
		}
		if n.ID != scene.NoNode {
			if spec, ok := scene.AnimationFromProps(n.Props); ok {
				key := n.ID.String() + "\u0000" + spec.Name
				finished := spec.Iterations > 0 && now.UnixMilli() >= spec.DurationMS*int64(spec.Iterations)
				if finished {
					if a.animStarted[key] {
						a.animStarted[key] = false
						a.events = append(a.events, AnimEvent{
							Node: n, Kind: "animation", Native: "onAnimationEnd",
							Name:    spec.Name,
							Elapsed: float64(spec.DurationMS) * float64(spec.Iterations) / 1000,
						})
					}
				} else if !a.animStarted[key] {
					a.animStarted[key] = true
					phase := float64(now.UnixMilli()%spec.DurationMS) / 1000
					a.events = append(a.events, AnimEvent{
						Node: n, Kind: "animation", Native: "onAnimationStart",
						Name: spec.Name, Elapsed: phase,
					})
				}
			}
		}
		for _, c := range n.Children {
			visit(c)
		}
	}
	visit(root)
}

// Active 报告是否有正在进行的过渡动画。动画期间每帧的插值值不同、但不产生
// Host Change（apply 在渲染时临时写 props），因此即使 Change 流为空也必须重绘。
// 增量帧路径（Window.Present）据此拒绝"无 Change 即复用"的短路。
func (a *Animator) Active() bool {
	return a != nil && len(a.anims) > 0
}

// numericProps 是可数值插值的属性集合。
var numericProps = map[string]bool{
	"width": true, "height": true, "opacity": true, "font-size": true,
	"padding": true, "border-radius": true, "border-width": true,
	"top": true, "right": true, "bottom": true, "left": true,
	"gap": true, "row-gap": true, "column-gap": true,
}

// colorProps 是可颜色插值的属性集合。
var colorProps = map[string]bool{"color": true, "bg": true, "background": true, "border": true}

// apply 对本帧场景树应用动画覆盖，返回 restore 函数。
func (a *Animator) apply(root *scene.Node, now time.Time) func() {
	type saved struct {
		n   *scene.Node
		key string
		old any
		hit bool
	}
	var savedVals []saved
	var visit func(*scene.Node)
	visit = func(n *scene.Node) {
		if n == nil {
			return
		}
		if trans := parseStyle(n.Props).transition; len(trans) > 0 && n.ID != scene.NoNode {
			for _, tr := range trans {
				if tr.property == "all" {
					continue
				}
				if numericProps[tr.property] {
					target, ok := propNum(n.Props[tr.property])
					if !ok {
						continue
					}
					k := animKey{n.ID, tr.property}
					prev, seen := a.targets[k]
					if !seen {
						// 首帧：无动画，直接采用初始值。
						a.targets[k] = target
						a.curNum[k] = target
					} else if prev != target {
						from := target
						if cur, has := a.curNum[k]; has {
							from = cur // 从当前值平滑衔接
						}
						st := &animState{
							from: from, to: target, start: now,
							duration: time.Duration(tr.duration) * time.Millisecond,
							easing:   tr.easing,
							node:     n, property: tr.property,
						}
						if tr.spring.Valid() {
							// 物理弹簧：从当前值起跳，初速取上一段动量（可打断续接）。
							v0 := 0.0
							if prior, has := a.anims[k]; has && prior.springMotion != nil {
								_, pv, _ := prior.springMotion.Sample(nowUnixSeconds(now))
								v0 = pv
							}
							motion := scene.NewSpringMotion(tr.spring, from, target, v0, nowUnixSeconds(now))
							st.springMotion = &motion
						}
						a.anims[k] = st
						a.targets[k] = target
						a.events = append(a.events, AnimEvent{
							Node: n, Kind: "transition", Native: "onTransitionStart",
							Property: tr.property, Elapsed: float64(tr.delay) / 1000,
						})
					}
					if v := a.sampleNum(k, now); v != nil {
						old, hit := n.Props[tr.property]
						n.Props[tr.property] = *v
						savedVals = append(savedVals, saved{n, tr.property, old, hit})
					}
				} else if colorProps[tr.property] {
					cs, ok := propString(n.Props[tr.property])
					if !ok {
						continue
					}
					target, ok := parseColor(cs)
					if !ok {
						continue
					}
					k := animKey{n.ID, tr.property}
					oldT, seen := a.colorTg[k]
					if !seen {
						a.colorTg[k] = target
						a.curCol[k] = target
					} else if oldT != target {
						from := target
						if cur, has := a.curCol[k]; has {
							from = cur
						}
						st := &animState{
							color: true, fromARGB: from, toARGB: target,
							start: now, duration: time.Duration(tr.duration) * time.Millisecond,
							easing: tr.easing,
							node:   n, property: tr.property,
						}
						if tr.spring.Valid() {
							v0 := 0.0
							if prior, has := a.anims[k]; has && prior.springMotion != nil {
								_, pv, _ := prior.springMotion.Sample(nowUnixSeconds(now))
								v0 = pv
							}
							motion := scene.NewSpringMotion(tr.spring, 0, 1, v0, nowUnixSeconds(now))
							st.springMotion = &motion
						}
						a.anims[k] = st
						a.colorTg[k] = target
						a.events = append(a.events, AnimEvent{
							Node: n, Kind: "transition", Native: "onTransitionStart",
							Property: tr.property, Elapsed: float64(tr.delay) / 1000,
						})
					}
					if v := a.sampleColor(k, now); v != nil {
						old, hit := n.Props[tr.property]
						n.Props[tr.property] = argbString(*v)
						savedVals = append(savedVals, saved{n, tr.property, old, hit})
					}
				}
			}
		}
		for _, c := range n.Children {
			visit(c)
		}
	}
	visit(root)
	return func() {
		for _, s := range savedVals {
			if s.hit {
				s.n.Props[s.key] = s.old
			} else {
				delete(s.n.Props, s.key)
			}
		}
	}
}

func (a *Animator) sampleNum(k animKey, now time.Time) *float64 {
	st, ok := a.anims[k]
	if !ok || st.color {
		return nil
	}
	// 物理弹簧分支：直接从 Core 引擎取当前位置（from/to 即实际数值）。
	if st.springMotion != nil {
		pos, _, settled := st.springMotion.Sample(nowUnixSeconds(now))
		if settled {
			v := st.to
			a.curNum[k] = v
			delete(a.anims, k)
			a.events = append(a.events, AnimEvent{
				Node: st.node, Kind: "transition", Native: "onTransitionEnd",
				Property: st.property, Elapsed: now.Sub(st.start).Seconds(),
			})
			return &v
		}
		a.curNum[k] = pos
		return &pos
	}
	elapsed := now.Sub(st.start)
	if elapsed >= st.duration {
		v := st.to
		a.curNum[k] = v
		delete(a.anims, k)
		a.events = append(a.events, AnimEvent{
			Node: st.node, Kind: "transition", Native: "onTransitionEnd",
			Property: st.property, Elapsed: st.duration.Seconds(),
		})
		return &v
	}
	t := easingValue(st.easing, float32(elapsed.Seconds()/st.duration.Seconds()))
	v := st.from + (st.to-st.from)*float64(t)
	a.curNum[k] = v
	return &v
}

func (a *Animator) sampleColor(k animKey, now time.Time) *uint32 {
	st, ok := a.anims[k]
	if !ok || !st.color {
		return nil
	}
	var t float64
	if st.springMotion != nil {
		// 颜色弹簧用 0→1 归一化运动，采样位置即插值权重（可 >1 产生过冲，lerpByte 会钳位）。
		pos, _, settled := st.springMotion.Sample(nowUnixSeconds(now))
		if settled {
			v := st.toARGB
			a.curCol[k] = v
			delete(a.anims, k)
			a.events = append(a.events, AnimEvent{
				Node: st.node, Kind: "transition", Native: "onTransitionEnd",
				Property: st.property, Elapsed: now.Sub(st.start).Seconds(),
			})
			return &v
		}
		t = pos
	} else {
		elapsed := now.Sub(st.start)
		if elapsed >= st.duration {
			v := st.toARGB
			a.curCol[k] = v
			delete(a.anims, k)
			a.events = append(a.events, AnimEvent{
				Node: st.node, Kind: "transition", Native: "onTransitionEnd",
				Property: st.property, Elapsed: st.duration.Seconds(),
			})
			return &v
		}
		t = float64(easingValue(st.easing, float32(elapsed.Seconds()/st.duration.Seconds())))
	}
	r := lerpByte(byte(st.fromARGB>>16&0xff), byte(st.toARGB>>16&0xff), t)
	g := lerpByte(byte(st.fromARGB>>8&0xff), byte(st.toARGB>>8&0xff), t)
	b := lerpByte(byte(st.fromARGB&0xff), byte(st.toARGB&0xff), t)
	al := lerpByte(byte(st.fromARGB>>24&0xff), byte(st.toARGB>>24&0xff), t)
	v := argb(uint32(al), uint32(r), uint32(g), uint32(b))
	a.curCol[k] = v
	return &v
}

// nowUnixSeconds 把帧时钟转成秒基准，供 Core SpringMotion 的解析解采样。
// 只要创建与采样用同一来源即可（SpringMotion 内部只做 now-start 的差分）。
func nowUnixSeconds(now time.Time) float64 {
	return float64(now.UnixNano()) / 1e9
}

func lerpByte(a, b byte, t float64) byte {
	v := float64(a) + (float64(b)-float64(a))*t
	if v < 0 {
		return 0
	}
	if v > 255 {
		return 255
	}
	return byte(v)
}

func argbString(c uint32) string {
	// CSS 8 位 hex 顺序是 #rrggbbaa；parseColor 也按此解析，保持一致。
	return "#" + hex2(byte(c>>16&0xff)) + hex2(byte(c>>8&0xff)) + hex2(byte(c&0xff)) + hex2(byte(c>>24&0xff))
}

func hex2(b byte) string {
	const h = "0123456789abcdef"
	return string([]byte{h[b>>4], h[b&0xf]})
}
