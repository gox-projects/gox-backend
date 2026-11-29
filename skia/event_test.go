package skia

// Skia 事件派发回归：Click/Input/Scroll/Submit/Key/Resize 经统一合成事件冒泡。

import (
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// eventNode 构造一个带若干事件 handler 的 div，handler 把收到的合成事件记入 log。
func eventNode(log *[]string, last *gxscene.SyntheticEvent) *gxscene.Node {
	n := elemNode("div", map[string]any{"width": 100, "height": 40})
	n.Handlers = map[string]any{
		"onClick": func(ctx gxscene.EventContext) {
			*log = append(*log, "click")
			*last = *ctx.Synthetic
		},
		"onInput": func(ctx gxscene.EventContext) {
			*log = append(*log, "input:"+ctx.Synthetic.Value())
		},
		"onChange": func(ctx gxscene.EventContext) {
			*log = append(*log, "change:"+ctx.Synthetic.Value())
		},
		"onScroll": func(ctx gxscene.EventContext) {
			top, left := ctx.Synthetic.ScrollOffset()
			*log = append(*log, "scroll")
			*last = *ctx.Synthetic
			_ = top
			_ = left
		},
		"onSubmit": func(ctx gxscene.EventContext) {
			*log = append(*log, "submit")
		},
		"onResize": func(ctx gxscene.EventContext) {
			w, h := ctx.Synthetic.ViewSize()
			*log = append(*log, "resize")
			*last = *ctx.Synthetic
			_ = w
			_ = h
		},
	}
	return n
}

func TestClickDispatch(t *testing.T) {
	var log []string
	var last gxscene.SyntheticEvent
	node := eventNode(&log, &last)
	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 200, Height: 100}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(node); err != nil {
		t.Fatal(err)
	}
	// 节点在 (0,0,100,40)，点 (10,10) 命中。
	if !w.Click(10, 10) {
		t.Fatal("Click 应命中并派发")
	}
	if len(log) != 1 || log[0] != "click" {
		t.Fatalf("click handler 未触发: log=%v", log)
	}
	if last.X != 10 || last.Y != 10 {
		t.Errorf("合成事件坐标错误: (%v,%v)", last.X, last.Y)
	}
	if last.Type != gxscene.EvClick || last.NativeName != "onClick" {
		t.Errorf("事件类型错误: type=%v native=%v", last.Type, last.NativeName)
	}
	if w.Click(150, 90) {
		t.Fatal("空白区域点击不应命中")
	}
}

func TestInputChangeDispatch(t *testing.T) {
	var log []string
	var last gxscene.SyntheticEvent
	node := eventNode(&log, &last)
	w := NewWindow()
	_ = w.Open(gxapp.WindowConfig{Width: 200, Height: 100})
	defer w.Close()
	if !w.Input(node, "onInput", "hello") {
		t.Fatal("onInput 应派发")
	}
	if !w.Input(node, "onChange", "world") {
		t.Fatal("onChange 应派发")
	}
	if len(log) != 2 || log[0] != "input:hello" || log[1] != "change:world" {
		t.Fatalf("输入事件字段错误: log=%v", log)
	}
}

func TestScrollSubmitDispatch(t *testing.T) {
	var log []string
	var last gxscene.SyntheticEvent
	node := eventNode(&log, &last)
	w := NewWindow()
	_ = w.Open(gxapp.WindowConfig{Width: 200, Height: 100})
	defer w.Close()
	if !w.Scroll(node, 42, 7) {
		t.Fatal("onScroll 应派发")
	}
	top, left := last.ScrollOffset()
	if top != 42 || left != 7 {
		t.Errorf("scroll 字段错误: (%v,%v)", top, left)
	}
	if !w.Submit(node) {
		t.Fatal("onSubmit 应派发")
	}
	if len(log) != 2 || log[1] != "submit" {
		t.Fatalf("submit 未派发: log=%v", log)
	}
}

func TestResizeDispatchToAll(t *testing.T) {
	var log1, log2 []string
	var last1, last2 gxscene.SyntheticEvent
	a := eventNode(&log1, &last1)
	b := eventNode(&log2, &last2)
	root := elemNode("div", map[string]any{"width": 200, "height": 100})
	root.Children = []*gxscene.Node{a, b}
	w := NewWindow()
	_ = w.Open(gxapp.WindowConfig{Width: 200, Height: 100})
	defer w.Close()
	if got := w.Resize(root, 800, 600); got != 2 {
		t.Fatalf("Resize 应派发到 2 个节点, got %d", got)
	}
	if len(log1) != 1 || len(log2) != 1 {
		t.Fatalf("两个 onResize handler 都应触发: %v / %v", log1, log2)
	}
	if w1, h1 := last1.ViewSize(); w1 != 800 || h1 != 600 {
		t.Errorf("resize 尺寸错误: (%v,%v)", w1, h1)
	}
}

func TestBubbleStopPropagation(t *testing.T) {
	var order []string
	child := elemNode("div", map[string]any{"width": 50, "height": 50})
	child.Handlers = map[string]any{
		"onClick": func(ctx gxscene.EventContext) {
			order = append(order, "child")
			ctx.Synthetic.StopPropagation()
		},
	}
	parent := elemNode("div", map[string]any{"width": 100, "height": 100})
	parent.Handlers = map[string]any{
		"onClick": func(ctx gxscene.EventContext) { order = append(order, "parent") },
	}
	parent.Children = []*gxscene.Node{child}
	w := NewWindow()
	_ = w.Open(gxapp.WindowConfig{Width: 200, Height: 100})
	defer w.Close()
	w.FireEvent(child, "onClick", 5, 5, nil, nil)
	if len(order) != 1 || order[0] != "child" {
		t.Fatalf("StopPropagation 应阻止父 handler: order=%v", order)
	}
}
