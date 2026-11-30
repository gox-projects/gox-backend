package skia

// 路由 + 转场动画的 Skia 端集成验证：router.View() 经 Skia 渲染，
// 包装节点的 opacity/transition props 能被 Animator 逐帧插值（fade 生效）。

import (
	"strings"
	"testing"
	"time"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/router"
	gxapp "github.com/robertpanvip/gox-core/runtime/app"
)

func routerView(label string) router.View {
	return func(r *router.Router) *gxscene.Instance {
		return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
			{Code: gxscene.OpElem, Arg: "div"},
			{Code: gxscene.OpChildText, Arg: label},
			{Code: gxscene.OpClose},
		}})
	}
}

func TestRouterSkiaRenderAndSwitch(t *testing.T) {
	r := router.New(router.WithTransition(router.NoTransition()))
	r.Register("/", routerView("HOME"))
	r.Register("/about", routerView("ABOUT"))

	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 200, Height: 100}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()

	inst := r.View()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	if n := w.DrawLog().Find("text", "HOME"); n == 0 {
		t.Fatalf("首帧应绘制 HOME, log=%v", w.DrawLog())
	}

	r.Navigate("/about")
	inst.Update()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	if n := w.DrawLog().Find("text", "ABOUT"); n == 0 {
		t.Fatalf("切换后应绘制 ABOUT, log=%v", w.DrawLog())
	}
	if n := w.DrawLog().Find("text", "HOME"); n != 0 {
		t.Fatalf("切换后不应再绘制 HOME, log=%v", w.DrawLog())
	}
}

func TestRouterFadeTransitionProps(t *testing.T) {
	// 包装节点必须带 transition=opacity…，Skia Animator 才能识别并插值。
	r := router.New(router.WithTransition(router.Fade(200 * time.Millisecond)))
	r.Register("/", routerView("HOME"))
	inst := r.View()

	wrapper := inst.Root().Children[0]
	if wrapper.Kind != "div" {
		t.Fatalf("包装节点应为 div, got %s", wrapper.Kind)
	}
	trans, ok := wrapper.Props["transition"].(string)
	if !ok || !strings.Contains(trans, "opacity") {
		t.Fatalf("包装节点应带 opacity transition: %v", wrapper.Props)
	}

	// 用 Skia Animator 验证 opacity 从 0→1 会逐帧插值。
	a := NewAnimator()
	t0 := time.Now()
	wrapper.Props["opacity"] = "1"
	a.apply(wrapper, t0)() // 首帧记录目标 1
	wrapper.Props["opacity"] = "0"
	a.apply(wrapper, t0)() // 目标变 0，启动动画
	restore := a.apply(wrapper, t0.Add(100*time.Millisecond))
	val, _ := propNum(wrapper.Props["opacity"])
	restore()
	if val <= 0 || val >= 1 {
		t.Fatalf("fade 中点 opacity 应在 0..1 之间（正在插值）, got %v", val)
	}
}
