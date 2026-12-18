package rustbackend

import (
	"testing"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestParseGesture(t *testing.T) {
	g, ok := ParseGesture(InputEvent{Event: "onLongPress", NodeID: "42"})
	if !ok || g.Kind != "longpress" {
		t.Fatalf("长按解析失败: %+v ok=%v", g, ok)
	}
	g, ok = ParseGesture(InputEvent{Event: "onSwipe", Value: "left:-60.0,2.0"})
	if !ok || g.Kind != "swipe" || g.Direction != SwipeLeft || g.DX != -60 || g.DY != 2 {
		t.Fatalf("轻扫解析失败: %+v ok=%v", g, ok)
	}
	// kind 兜底（只填 kind 的接入方）。
	g, ok = ParseGesture(InputEvent{Kind: "longpress"})
	if !ok || g.Kind != "longpress" {
		t.Fatalf("kind 兜底失败: %+v ok=%v", g, ok)
	}
	if _, ok = ParseGesture(InputEvent{Event: "onClick"}); ok {
		t.Fatal("普通点击不应解析为手势")
	}
}

func TestDispatchGestureEventToHandler(t *testing.T) {
	var firedEvent string
	var gotDir string
	inst := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpEvent, Key: "onLongPress", Slot: 0},
		{Code: scene.OpEvent, Key: "onSwipe", Slot: 1},
		{Code: scene.OpClose},
	}, N: 2},
		func() any {
			return func(ctx scene.EventContext) { firedEvent = "onLongPress" }
		},
		func() any {
			return func(ctx scene.EventContext) {
				firedEvent = "onSwipe"
				gotDir, _, _ = stringsCut(ctx.Synthetic.Value(), ":")
			}
		},
	)
	node := inst.Root().Children[0]
	node.ID = 42

	// 长按派发。
	if !DispatchGestureEvent(inst.Root(), InputEvent{Event: "onLongPress", NodeID: "42"}) {
		t.Fatal("长按未找到目标节点")
	}
	if firedEvent != "onLongPress" {
		t.Fatalf("长按 handler 未触发: %q", firedEvent)
	}

	// 轻扫派发 + 方向数据可读。
	if !DispatchGestureEvent(inst.Root(), InputEvent{Event: "onSwipe", NodeID: "42", Value: "up:3.0,-80.0"}) {
		t.Fatal("轻扫未找到目标节点")
	}
	if firedEvent != "onSwipe" || gotDir != "up" {
		t.Fatalf("轻扫 handler/方向错误: event=%q dir=%q", firedEvent, gotDir)
	}
}

// stringsCut 是 strings.Cut 的本地等价（保持测试 import 精简）。
func stringsCut(s, sep string) (string, string, bool) {
	for i := 0; i+len(sep) <= len(s); i++ {
		if s[i:i+len(sep)] == sep {
			return s[:i], s[i+len(sep):], true
		}
	}
	return s, "", false
}
