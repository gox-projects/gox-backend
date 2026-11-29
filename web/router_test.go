package gxweb

// 路由 + 转场的 Web 端（memDriver）集成验证：router.View() 渲染后，
// 包装节点的 opacity/transition 以 style 形式落到 DOM，切页命中正确。

import (
	"strings"
	"testing"
	"time"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/router"
)

func webRouterView(label string) router.View {
	return func(r *router.Router) *gxscene.Instance {
		return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
			{Code: gxscene.OpElem, Arg: "div"},
			{Code: gxscene.OpChildText, Arg: label},
			{Code: gxscene.OpClose},
		}})
	}
}

// collectText 递归收集 memDriver DOM 的文本。
func collectText(d *memDriver, e ElemID, out *[]string) {
	el := d.Element(e)
	if el == nil {
		return
	}
	if el.text != "" {
		*out = append(*out, el.text)
	}
	for _, c := range el.children {
		collectText(d, c, out)
	}
}

func TestRouterWebRenderAndSwitch(t *testing.T) {
	r := router.New(router.WithTransition(router.Fade(200 * time.Millisecond)))
	r.Register("/", webRouterView("HOME"))
	r.Register("/about", webRouterView("ABOUT"))

	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(gxapp.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	inst := r.View()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}

	// 递归找带 opacity style 的包装节点（#root 有两层透明包装）。
	var findWrapper func(e ElemID) *memElem
	findWrapper = func(e ElemID) *memElem {
		el := d.Element(e)
		if el == nil {
			return nil
		}
		if _, ok := el.styles["opacity"]; ok {
			return el
		}
		for _, c := range el.children {
			if found := findWrapper(c); found != nil {
				return found
			}
		}
		return nil
	}
	wrapper := findWrapper(d.Root())
	if wrapper == nil {
		t.Fatal("应有带 opacity 的包装节点")
	}
	if tr := wrapper.styles["transition"]; !strings.Contains(tr, "opacity") {
		t.Fatalf("包装节点应有 opacity transition: %v", wrapper.styles)
	}

	texts := []string{}
	collectText(d, d.Root(), &texts)
	if !strings.Contains(strings.Join(texts, " "), "HOME") {
		t.Fatalf("首帧应含 HOME: %v", texts)
	}

	r.Navigate("/about")
	inst.Update()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	texts = []string{}
	collectText(d, d.Root(), &texts)
	joined := strings.Join(texts, " ")
	if !strings.Contains(joined, "ABOUT") || strings.Contains(joined, "HOME") {
		t.Fatalf("切换后应只含 ABOUT: %v", texts)
	}
}
