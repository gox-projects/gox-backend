package gxweb

// 全局事件（onResize / onScroll）回投回归：window 级事件遍历场景树派发到注册节点。

import (
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

func mkDiv(id gxscene.NodeID) *gxscene.Node {
	return &gxscene.Node{
		Type: gxscene.NodeDiv, Kind: "div", ID: id,
		Props: map[string]any{"width": 100, "height": 50},
	}
}

func globalEventTree(onResize, onScroll func(gxscene.EventContext)) *gxscene.Node {
	// 根下两个子节点：一个注册 onResize，一个注册 onScroll。
	root := mkDiv(1)
	a := mkDiv(2)
	b := mkDiv(3)
	if onResize != nil {
		a.Handlers = map[string]any{"onResize": onResize}
	}
	if onScroll != nil {
		b.Handlers = map[string]any{"onScroll": onScroll}
	}
	root.Children = []*gxscene.Node{a, b}
	return root
}

func TestGlobalResizeDispatch(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(gxapp.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	var gotW, gotH float64
	fired := 0
	root := globalEventTree(func(ctx gxscene.EventContext) {
		fired++
		gotW, gotH = ctx.Synthetic.ViewSize()
	}, nil)
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	// 模拟 window resize 事件从驱动回投。
	d.FireGlobal("resize", FiredEvent{Name: "resize", Width: 800, Height: 600})
	if fired != 1 {
		t.Fatalf("onResize 应触发一次, fired=%d", fired)
	}
	if gotW != 800 || gotH != 600 {
		t.Fatalf("resize 尺寸错误: (%v,%v)", gotW, gotH)
	}
}

func TestGlobalScrollDispatch(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(gxapp.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	var top, left float64
	fired := 0
	root := globalEventTree(nil, func(ctx gxscene.EventContext) {
		fired++
		top, left = ctx.Synthetic.ScrollOffset()
	})
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	d.FireGlobal("scroll", FiredEvent{Name: "scroll", ScrollTop: 42, ScrollLeft: 7})
	if fired != 1 {
		t.Fatalf("onScroll 应触发一次, fired=%d", fired)
	}
	if top != 42 || left != 7 {
		t.Fatalf("scroll 偏移错误: (%v,%v)", top, left)
	}
}

func TestFireEventScrollFields(t *testing.T) {
	// 普通 FireEvent 也应按字段把 scroll/size 写入 Data。
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(gxapp.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	node := mkDiv(10)
	node.Handlers = map[string]any{
		"onScroll": func(ctx gxscene.EventContext) {
			top, left := ctx.Synthetic.ScrollOffset()
			if top != 10 || left != 2 {
				t.Errorf("scroll 字段错误: (%v,%v)", top, left)
			}
		},
	}
	if err := w.Draw(node); err != nil {
		t.Fatal(err)
	}
	w.FireEvent(FiredEvent{
		Name: "onScroll", NodeID: node.ID, ScrollTop: 10, ScrollLeft: 2,
	})
}

// TestAllGlobalEventsRegistered 验证 Open 时注册了全部全局事件（9 个），
// 且每个都能通过 FireGlobal 派发到注册了对应 handler 的节点。
// 防止新增全局事件时漏注册，或只在部分事件上验证。
func TestAllGlobalEventsRegistered(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(gxapp.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	defer w.Close()

	// 期望注册的 DOM 全局事件名 → GX 原生 handler 名。
	want := []struct{ dom, native string }{
		{"resize", "onResize"}, {"scroll", "onScroll"},
		{"load", "onLoad"}, {"unload", "onUnload"}, {"beforeunload", "onBeforeUnload"},
		{"visibilitychange", "onVisibilityChange"}, {"pageshow", "onPageShow"},
		{"pagehide", "onPageHide"}, {"error", "onError"},
	}
	// 先检查注册清单齐全。
	for _, e := range want {
		if _, ok := d.globalListeners[e.dom]; !ok {
			t.Errorf("全局事件 %q 未注册（Open 时漏了 ListenGlobal）", e.dom)
		}
	}

	// 构造一棵树，每个节点注册一个事件 handler，逐一触发验证派发链路。
	root := mkDiv(1)
	handlers := map[string]any{}
	fired := map[string]bool{}
	for i, e := range want {
		native, dom := e.native, e.dom
		handlers[native] = func(ctx gxscene.EventContext) { fired[dom] = true }
		_ = i
	}
	child := mkDiv(2)
	child.Handlers = handlers
	root.Children = []*gxscene.Node{child}
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	for _, e := range want {
		d.FireGlobal(e.dom, FiredEvent{Name: e.dom})
		if !fired[e.dom] {
			t.Errorf("全局事件 %q 派发失败：handler %q 未触发", e.dom, e.native)
		}
	}
}

func TestGlobalLifecycleDispatch(t *testing.T) {
	// 文档生命周期事件（visibilitychange/pageshow）也应通过全局链路派发字段。
	cases := []struct {
		name   string
		native string
		f      FiredEvent
		check  func(ctx gxscene.EventContext) bool
	}{
		{"visibilitychange", "onVisibilityChange",
			FiredEvent{Name: "visibilitychange", VisibilityState: "hidden"},
			func(ctx gxscene.EventContext) bool { return ctx.Synthetic.VisibilityState() == "hidden" }},
		{"pageshow", "onPageShow",
			FiredEvent{Name: "pageshow", Persisted: true},
			func(ctx gxscene.EventContext) bool { return ctx.Synthetic.IsPersisted() }},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			d := newMemDriver()
			w := NewWithDriver(d)
			if err := w.Open(gxapp.DefaultConfig()); err != nil {
				t.Fatal(err)
			}
			defer w.Close()
			fired := 0
			root := mkDiv(1)
			child := mkDiv(2)
			child.Handlers = map[string]any{c.native: func(ctx gxscene.EventContext) {
				fired++
				if !c.check(ctx) {
					t.Errorf("%s 字段错误", c.native)
				}
			}}
			root.Children = []*gxscene.Node{child}
			if err := w.Draw(root); err != nil {
				t.Fatal(err)
			}
			d.FireGlobal(c.name, c.f)
			if fired != 1 {
				t.Fatalf("%s 应触发一次, fired=%d", c.native, fired)
			}
		})
	}
}
