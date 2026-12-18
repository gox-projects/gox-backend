package rustbackend

// 手势事件派发助手（长按 / 轻扫）。
//
// Rust 后端的手势状态机（gesture.rs）把驻留超时判为 onLongPress、快速定向滑动
// 判为 onSwipe，回投 wire 事件（kind=click、event=onLongPress/onSwipe、value=方向）。
// 本助手把这些事件派发到场景树上对应节点的同名 handler，供 demo / 探针复用，
// 避免每个应用各写一遍、口径漂移。与 hover.go 的 DispatchHoverEvent 同风格。

import (
	"fmt"
	"strings"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// SwipeDirection 是轻扫方向（从 value "left:dx,dy" 的前缀解析）。
type SwipeDirection string

const (
	SwipeLeft  SwipeDirection = "left"
	SwipeRight SwipeDirection = "right"
	SwipeUp    SwipeDirection = "up"
	SwipeDown  SwipeDirection = "down"
)

// Gesture 是解析后的手势事件，供业务 handler 读取。
type Gesture struct {
	Kind      string         // "longpress" / "swipe"
	Direction SwipeDirection // 仅 swipe 有效
	DX, DY    float64        // 仅 swipe 有效：总位移
}

// ParseGesture 从 InputEvent 解析手势。非手势事件返回 ok=false。
func ParseGesture(ev InputEvent) (Gesture, bool) {
	switch ev.Event {
	case "onLongPress":
		return Gesture{Kind: "longpress"}, true
	case "onSwipe":
		// value 形如 "left:-60.0,2.0"
		dir, dx, dy := "", 0.0, 0.0
		if i := strings.IndexByte(ev.Value, ':'); i >= 0 {
			dir = ev.Value[:i]
			rest := ev.Value[i+1:]
			if j := strings.IndexByte(rest, ','); j >= 0 {
				_, _ = fmt.Sscanf(rest[:j], "%f", &dx)
				_, _ = fmt.Sscanf(rest[j+1:], "%f", &dy)
			}
		}
		return Gesture{Kind: "swipe", Direction: SwipeDirection(dir), DX: dx, DY: dy}, true
	}
	// 兼容只填 kind 的接入方。
	switch ev.Kind {
	case "longpress":
		return Gesture{Kind: "longpress"}, true
	case "swipe":
		return ParseGesture(InputEvent{Event: "onSwipe", Value: ev.Value})
	}
	return Gesture{}, false
}

// DispatchGestureEvent 把 onLongPress / onSwipe 事件派发到目标节点的
// 同名 handler（长按 → onLongPress，轻扫 → onSwipe）。返回值语义同
// DispatchHoverEvent：找到目标即为 true（即使未绑定 handler）。
func DispatchGestureEvent(root *scene.Node, ev InputEvent) bool {
	if root == nil || ev.NodeID == "" {
		return false
	}
	var native string
	switch ev.Event {
	case "onLongPress":
		native = "onLongPress"
	case "onSwipe":
		native = "onSwipe"
	default:
		return false
	}
	n := findNodeByID(root, ev.NodeID)
	if n == nil {
		return false
	}
	n.DispatchBubble(native, ev.EventContext(n))
	return true
}
