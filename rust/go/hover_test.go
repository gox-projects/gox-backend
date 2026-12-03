package rustbackend

import (
	"testing"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// hoverTree 构造一个带 onMouseEnter/onMouseLeave handler 的节点，返回根与节点 id。
func hoverTree(t *testing.T) (*scene.Node, string, *int, *int) {
	t.Helper()
	enters, leaves := 0, 0
	inst := scene.Render(scene.Template{N: 2, Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpEvent, Key: "onMouseEnter", Slot: 0},
		{Code: scene.OpEvent, Key: "onMouseLeave", Slot: 1},
		{Code: scene.OpClose},
	}},
		func() any { return scene.Handler(func(scene.EventContext) { enters++ }) },
		func() any { return scene.Handler(func(scene.EventContext) { leaves++ }) },
	)
	root := inst.Root()
	child := root.Children[0]
	return root, child.ID.String(), &enters, &leaves
}

func TestDispatchHoverEventEnterLeave(t *testing.T) {
	root, id, enters, leaves := hoverTree(t)

	if !DispatchHoverEvent(root, InputEvent{Kind: "mouse_enter", NodeID: id, Event: "onMouseEnter"}) {
		t.Fatal("mouse_enter 未找到目标节点")
	}
	if *enters != 1 {
		t.Errorf("onMouseEnter 触发次数 = %d, want 1", *enters)
	}
	if !DispatchHoverEvent(root, InputEvent{Kind: "mouse_leave", NodeID: id, Event: "onMouseLeave"}) {
		t.Fatal("mouse_leave 未找到目标节点")
	}
	if *leaves != 1 {
		t.Errorf("onMouseLeave 触发次数 = %d, want 1", *leaves)
	}
}

func TestDispatchHoverEventEventFieldWins(t *testing.T) {
	root, id, enters, _ := hoverTree(t)
	// kind 缺省时用 event 字段兜底映射到 onMouseEnter。
	DispatchHoverEvent(root, InputEvent{Kind: "", NodeID: id, Event: "onMouseEnter"})
	if *enters != 1 {
		t.Errorf("event 字段兜底未触发 onMouseEnter: %d", *enters)
	}
}

func TestDispatchHoverEventIgnored(t *testing.T) {
	root, id, enters, leaves := hoverTree(t)
	if DispatchHoverEvent(root, InputEvent{Kind: "click", NodeID: id, Event: "onClick"}) {
		t.Error("非 hover kind 不应被消费")
	}
	if DispatchHoverEvent(root, InputEvent{Kind: "mouse_enter", NodeID: ""}) {
		t.Error("空 NodeID 不应被消费")
	}
	if DispatchHoverEvent(root, InputEvent{Kind: "mouse_enter", NodeID: "no-such-id"}) {
		t.Error("未知节点不应被消费")
	}
	if *enters != 0 || *leaves != 0 {
		t.Errorf("不应触发任何 handler: enters=%d leaves=%d", *enters, *leaves)
	}
}
