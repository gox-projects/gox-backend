//go:build js && wasm

// demo/main.go：在真实浏览器里跑 gxrouter 转场的演示程序。
//
// 走完整 gxapp + gxrouter + gxweb 链路：三个页面（首页 / 列表 / 关于），
// 切换用 fade 转场，转场时长拉长到 1.2s 便于逐帧截图。
// 页面背景/布局用静态 class 交给 CSS，标题/副标题用动态 style getter。
package main

import (
	"syscall/js"
	"time"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	gxrouter "github.com/robertpanvip/gox-core/runtime/router"
	gxweb "github.com/gox-projects/gox-backend/web"
)

// pageView 生成一个带 class 背景 + 标题 + 副标题的页面节点。
func pageView(cls, title, subtitle string) gxrouter.View {
	return func(r *gxrouter.Router) *gxscene.Instance {
		return gxscene.Render(gxscene.Template{
			Ops: []gxscene.Op{
				{Code: gxscene.OpElem, Arg: "div"},
				{Code: gxscene.OpAttr, Key: "class", Arg: cls},
				{Code: gxscene.OpElem, Arg: "h1"},
				{Code: gxscene.OpDynAttr, Key: "style", Slot: 0},
				{Code: gxscene.OpChildText, Arg: title},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpElem, Arg: "p"},
				{Code: gxscene.OpDynAttr, Key: "style", Slot: 1},
				{Code: gxscene.OpChildText, Arg: subtitle},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpClose},
			},
			N: 2,
		},
			// slot 0：h1 样式
			func() any {
				return map[string]any{
					"color": "#fff", "font-size": "64px",
					"font-family": "Noto Sans CJK SC, sans-serif",
					"margin": "0 0 18px 0", "letter-spacing": "6px",
				}
			},
			// slot 1：p 样式
			func() any {
				return map[string]any{
					"color": "#ffffffcc", "font-size": "26px",
					"font-family": "Noto Sans CJK SC, sans-serif",
					"margin": "0",
				}
			},
		)
	}
}

func main() {
	g := js.Global()

	pages := []struct {
		path, cls, title, sub string
	}{
		{"/", "gx-page gx-home", "首页", "GoX Router · 淡入转场演示"},
		{"/list", "gx-page gx-list", "列表", "从首页切换到列表页"},
		{"/about", "gx-page gx-about", "关于", "真实浏览器中的 CSS 插值"},
	}

	// 转场拉长到 1.2s；注入 JS 驱动的 FrameScheduler：play() 先把 opacity 置 0，
	// 把「推进到 1」的回调存到 window.__gxFrameCb，由 playwright 主动触发。
	r := gxrouter.New(gxrouter.WithTransition(gxrouter.Fade(1200 * time.Millisecond)))
	r.SetFrameScheduler(&jsFrameScheduler{})
	for _, p := range pages {
		pg := p
		r.Register(pg.path, pageView(pg.cls, pg.title, pg.sub))
	}

	app, err := gxapp.OpenWith(gxapp.WindowConfig{Title: "GoX Router Demo"}, gxweb.MustOpen("#app"))
	if err != nil {
		g.Set("__gxError", err.Error())
		g.Set("__gxReady", true)
		return
	}
	if err := app.Render(func() any { return r.View() }); err != nil {
		g.Set("__gxError", err.Error())
		g.Set("__gxReady", true)
		return
	}

	// __gxNav：走真实导航 + 转场状态机。
	g.Set("__gxNav", js.FuncOf(func(this js.Value, args []js.Value) any {
		if len(args) > 0 {
			r.Navigate(args[0].String())
		}
		return nil
	}))
	// __gxCur：读当前路径，便于脚本确认切页完成。
	g.Set("__gxCur", js.FuncOf(func(this js.Value, args []js.Value) any {
		return r.Current()
	}))

	g.Set("__gxReady", true)
	<-make(chan struct{})
}

// jsFrameScheduler 把 AfterFrame 回调暴露给 JS：play() 里 opacity 置 0 后，
// router 调 AfterFrame(advance)，这里存成 window.__gxFrameCb，由脚本决定
// 何时执行，从而让 CSS transition 有一个确定的 opacity=0 起点帧。
type jsFrameScheduler struct{}

func (*jsFrameScheduler) AfterFrame(fn func(int64)) {
	js.Global().Set("__gxFrameCb", js.FuncOf(func(this js.Value, args []js.Value) any {
		fn(time.Now().UnixMilli())
		return nil
	}))
}
