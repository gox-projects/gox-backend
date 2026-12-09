package rustbackend
// 端到端闭合验证动画事件派发链路：协议字段 → EventContext → DispatchBubble → handler。

import (
	"testing"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// 端到端闭合验证：onTransitionEnd handler 能被命中，且事件字段可读。
func TestAnimEventDispatchToHandler(t *testing.T) {
	var gotProp string
	var gotElapsed float64
	fired := false
	inst := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpEvent, Key: "onTransitionEnd", Slot: 0},
		{Code: scene.OpClose},
	}, N: 1}, func() any {
		return func(ctx scene.EventContext) {
			fired = true
			gotProp, gotElapsed, _ = ctx.Synthetic.TransitionInfo()
		}
	})
	node := inst.Root().Children[0]
	ev := InputEvent{Kind: "transition", Event: "onTransitionEnd", PropertyName: "opacity", ElapsedTime: 0.16}
	ctx := ev.EventContext(node)
	if !node.DispatchBubble("onTransitionEnd", ctx) {
		t.Fatal("onTransitionEnd handler 未被命中")
	}
	if !fired || gotProp != "opacity" || (gotElapsed-0.16) > 0.001 {
		t.Fatalf("handler 字段错误: fired=%v prop=%q elapsed=%v", fired, gotProp, gotElapsed)
	}
}
