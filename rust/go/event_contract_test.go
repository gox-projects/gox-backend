package rustbackend

// InputEvent → 统一合成事件转换的契约测试：字段按 gxscene.EventField* 落位，
// 与 Skia/Web 端口径一致，业务 handler 只读 SyntheticEvent 即可跨后端复用。

import (
	"testing"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

func testNode() *gxscene.Node {
	return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpClose},
	}}).Root().Children[0]
}

func TestInputEventEventContextValue(t *testing.T) {
	ev := InputEvent{Kind: "input", Event: "onInput", Value: "hello"}
	ctx := ev.EventContext(testNode())
	if ctx.Synthetic.Value() != "hello" {
		t.Fatalf("value 未映射: %q", ctx.Synthetic.Value())
	}
	if ctx.Synthetic.Type != gxscene.EvInput {
		t.Fatalf("事件类型错误: %v", ctx.Synthetic.Type)
	}
}

func TestInputEventEventContextScroll(t *testing.T) {
	ev := InputEvent{Kind: "scroll", Event: "onScroll", ScrollTop: 42, ScrollLeft: 7}
	ctx := ev.EventContext(testNode())
	top, left := ctx.Synthetic.ScrollOffset()
	if top != 42 || left != 7 {
		t.Fatalf("scroll 字段错误: (%v,%v)", top, left)
	}
	if ctx.Synthetic.Type != gxscene.EvScroll {
		t.Fatalf("事件类型错误: %v", ctx.Synthetic.Type)
	}
	// wheel 也按 scroll 语义映射。
	ev = InputEvent{Kind: "wheel", Event: "onScroll", ScrollTop: 5}
	ctx = ev.EventContext(testNode())
	if top, _ = ctx.Synthetic.ScrollOffset(); top != 5 {
		t.Fatalf("wheel scroll 字段错误: %v", top)
	}
}

func TestInputEventEventContextResize(t *testing.T) {
	ev := InputEvent{Kind: "resize", Event: "onResize", Width: 800, Height: 600}
	ctx := ev.EventContext(testNode())
	w, h := ctx.Synthetic.ViewSize()
	if w != 800 || h != 600 {
		t.Fatalf("resize 尺寸错误: (%v,%v)", w, h)
	}
	if ctx.Synthetic.Type != gxscene.EvResize {
		t.Fatalf("事件类型错误: %v", ctx.Synthetic.Type)
	}
}

func TestInputEventEventContextFallbackName(t *testing.T) {
	// event 为空时按 kind 兜底 onClick。
	ev := InputEvent{Kind: "click"}
	ctx := ev.EventContext(testNode())
	if ctx.Synthetic.NativeName != "onClick" || ctx.Synthetic.Type != gxscene.EvClick {
		t.Fatalf("兜底事件名错误: native=%q type=%v", ctx.Synthetic.NativeName, ctx.Synthetic.Type)
	}
}
