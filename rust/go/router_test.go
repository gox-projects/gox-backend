package rustbackend

// 路由 + 转场的 Rust 端集成验证：router.View() 场景经 Window.Present 序列化，
// 包装节点的 opacity/transition prop 随全量帧发出，切页产生增量帧。

import (
	"bytes"
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/router"
)

func rustRouterView(label string) router.View {
	return func(r *router.Router) *gxscene.Instance {
		return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
			{Code: gxscene.OpElem, Arg: "div"},
			{Code: gxscene.OpChildText, Arg: label},
			{Code: gxscene.OpClose},
		}})
	}
}

func TestRouterRustPresentAndSwitch(t *testing.T) {
	r := router.New(router.WithTransition(router.Fade(200 * 1e6)))
	r.Register("/", rustRouterView("HOME"))
	r.Register("/about", rustRouterView("ABOUT"))
	inst := r.View()
	inst.EnableChanges()

	p := &presentProbe{}
	w := newProbeWindow(p)

	// 首帧全量：包装节点应把 opacity/transition 带进场景树。
	if err := w.Present(&gxapp.Frame{Root: inst.Root(), Version: 1, FullSync: true}); err != nil {
		t.Fatal(err)
	}
	if p.calls != 1 || magicOf(p.frames) != binMagic {
		t.Fatalf("首帧应全量: calls=%d magic=%x", p.calls, magicOf(p.frames))
	}
	wrapper := inst.Root().Children[0]
	if wrapper.Props["transition"] == nil || wrapper.Props["opacity"] == nil {
		t.Fatalf("包装节点应带 opacity/transition props: %v", wrapper.Props)
	}
	firstFrame := append([]byte(nil), p.frames...)

	// 切页 + opacity 变化 → 增量帧，内容与首帧不同。
	r.Navigate("/about")
	inst.Update()
	changes := inst.TakeChanges()
	if len(changes) == 0 {
		t.Fatal("切页应产生变更指令")
	}
	if err := w.Present(&gxapp.Frame{Root: inst.Root(), Version: 2, Changes: changes}); err != nil {
		t.Fatal(err)
	}
	if p.calls != 2 {
		t.Fatalf("切页应产生第二帧, calls=%d", p.calls)
	}
	if bytes.Equal(p.frames, firstFrame) {
		t.Fatal("切页后帧内容应与首帧不同")
	}
}
