package rustbackend

// 鼠标移入/移出事件派发助手。
//
// Rust 后端在 CursorMoved / CursorLeft 命中节点变化时回投 mouse_enter /
// mouse_leave（node_id 为命中节点）。这两个 kind 本身只是「原始事件」，要让
// Tooltip 等依赖 onMouseEnter / onMouseLeave 的组件真正收到，需要接入层把
// 它们转成场景树上的标准事件派发。本文件提供跨 demo / 探针复用的统一实现，
// 避免每个应用各写一遍、口径漂移。
//
// 用法（dispatcher 内）：
//
//	win.SetDispatcher(func(ev rb.InputEvent) {
//	    rb.DispatchHoverEvent(app.Instance().Root(), ev)
//	    ...
//	})

import (
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// DispatchHoverEvent 把 mouse_enter / mouse_leave 输入事件派发到场景树上对应
// 节点的 onMouseEnter / onMouseLeave handler。
// 返回是否找到了目标节点（即使该节点没绑定 handler 也算找到）。
// 其它 kind 直接返回 false，交给调用方继续处理。
func DispatchHoverEvent(root *scene.Node, ev InputEvent) bool {
	if root == nil || ev.NodeID == "" {
		return false
	}
	var native string
	switch ev.Kind {
	case "mouse_enter":
		native = "onMouseEnter"
	case "mouse_leave":
		native = "onMouseLeave"
	case "":
		// kind 缺省时从 event 字段反推（兼容只填 event 的接入方）。
		switch ev.Event {
		case "onMouseEnter":
			native = "onMouseEnter"
		case "onMouseLeave":
			native = "onMouseLeave"
		default:
			return false
		}
	default:
		return false
	}
	// 优先用 Rust 回投的 event 字段（已填 onMouseEnter/onMouseLeave），缺省则用上面的映射。
	if ev.Event == "onMouseEnter" || ev.Event == "onMouseLeave" {
		native = ev.Event
	}
	n := findNodeByID(root, ev.NodeID)
	if n == nil {
		return false
	}
	n.DispatchBubble(native, ev.EventContext(n))
	return true
}
