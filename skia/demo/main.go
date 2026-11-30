// demo/main.go：用真实 Skia 桌面离屏渲染栈逐帧导出 gxrouter 淡入转场序列。
//
// 以 gxrouter.View() 的真实场景树为输入，走默认 ScopeGroup：只把稳定包装节点的
// opacity 设为 0→1 的采样值，由产品代码的组透明度（applyGroupOpacity）自动作用
// 于整棵子树（无需再手动逐节点写 opacity）。每帧调用 Window.Draw（与桌面 GUI
// 相同的布局/绘制协议），从 Window.Pixels() 读 RGBA8888 写成 PNG。
//
// 这验证了两件事同时成立：① router 转场只写包装节点即可驱动淡入；② Skia 桌面
// 渲染栈的 CSS opacity 组语义正确（祖先 opacity 作用于整棵子树）。
package main

import (
	"fmt"
	"image"
	"image/color"
	"image/png"
	"os"
	"path/filepath"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	gxrouter "github.com/robertpanvip/gox-core/runtime/router"

	gxskia "github.com/robertpanvip/gox-backend-skia"
)

const (
	W = 720
	H = 440
)

// page 造一页：纯色背景 + 居中大字（Skia 能完整渲染 bg/color/font-size/居中）。
func page(bg, title, sub string) gxrouter.View {
	return func(r *gxrouter.Router) *gxscene.Instance {
		return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
			{Code: gxscene.OpElem, Arg: "div"},
			{Code: gxscene.OpAttr, Key: "width", Arg: fmt.Sprintf("%d", W)},
			{Code: gxscene.OpAttr, Key: "height", Arg: fmt.Sprintf("%d", H)},
			{Code: gxscene.OpAttr, Key: "bg", Arg: bg},
			{Code: gxscene.OpAttr, Key: "flex-direction", Arg: "column"},
			{Code: gxscene.OpAttr, Key: "align-items", Arg: "center"},
			{Code: gxscene.OpAttr, Key: "justify-content", Arg: "center"},
			{Code: gxscene.OpElem, Arg: "div"},
			{Code: gxscene.OpAttr, Key: "color", Arg: "#ffffff"},
			{Code: gxscene.OpAttr, Key: "font-size", Arg: "72"},
			{Code: gxscene.OpAttr, Key: "weight", Arg: "bold"},
			{Code: gxscene.OpChildText, Arg: title},
			{Code: gxscene.OpClose},
			{Code: gxscene.OpElem, Arg: "div"},
			{Code: gxscene.OpAttr, Key: "color", Arg: "#eef2ff"},
			{Code: gxscene.OpAttr, Key: "font-size", Arg: "24"},
			{Code: gxscene.OpChildText, Arg: sub},
			{Code: gxscene.OpClose},
			{Code: gxscene.OpClose},
		}})
	}
}

// easeOut 与 gxrouter.Fade 默认缓动一致（1-(1-p)^2）。
func easeOut(p float64) float64 {
	if p <= 0 { return 0 }
	if p >= 1 { return 1 }
	return 1 - (1-p)*(1-p)
}

func savePNG(path string, rgba []byte) error {
	img := image.NewRGBA(image.Rect(0, 0, W, H))
	for i := 0; i < W*H; i++ {
		img.Pix[i*4+0] = rgba[i*4+0]
		img.Pix[i*4+1] = rgba[i*4+1]
		img.Pix[i*4+2] = rgba[i*4+2]
		img.Pix[i*4+3] = rgba[i*4+3]
	}
	// 透明像素合成到白色底（模拟桌面窗口背景），让淡入可见。
	out := image.NewRGBA(image.Rect(0, 0, W, H))
	for y := 0; y < H; y++ {
		for x := 0; x < W; x++ {
			s := img.RGBAAt(x, y)
			a := float64(s.A) / 255.0
			r := float64(s.R)*a + 255*(1-a)
			g := float64(s.G)*a + 255*(1-a)
			b := float64(s.B)*a + 255*(1-a)
			out.Set(x, y, color.RGBA{uint8(r), uint8(g), uint8(b), 255})
		}
	}
	f, err := os.Create(path)
	if err != nil { return err }
	defer f.Close()
	return png.Encode(f, out)
}

func main() {
	outDir := "/workspace/desktop-transition-native-frames"
	os.MkdirAll(outDir, 0755)
	entries, _ := os.ReadDir(outDir)
	for _, e := range entries {
		if filepath.Ext(e.Name()) == ".png" {
			os.Remove(filepath.Join(outDir, e.Name()))
		}
	}

	// 用 NoTransition 关掉 router 内部的 opacity 驱动（避免其定时器与我们的
	// 逐帧采样冲突）。组透明度是渲染层能力，与 router 的转场配置无关：
	// 我们手动设 wrapper opacity，applyGroupOpacity 照样作用于整棵子树。
	r := gxrouter.New(gxrouter.WithTransition(gxrouter.NoTransition()))
	r.Register("/", page("#3457c8", "首页", "GoX Router · 桌面端淡入转场"))
	r.Register("/list", page("#c8324b", "列表", "从首页切换到列表页"))

	inst := r.View()
	root := inst.Root()
	wrapper := root.Children[0] // 稳定包装节点

	w := gxskia.NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: W, Height: H}); err != nil {
		fmt.Fprintln(os.Stderr, "Open:", err); os.Exit(1)
	}
	defer w.Close()

	// 首帧：首页，wrapper opacity=1（组透明度把 1 传给整棵子树，正常显示）。
	wrapper.Props["opacity"] = "1"
	if err := w.Draw(root); err != nil { fmt.Fprintln(os.Stderr, err); os.Exit(1) }
	savePNG(filepath.Join(outDir, "00-home.png"), w.Pixels())

	// 切页到列表。用 NoTransition 的语义：这里我们自己按帧采样 opacity，
	// 关掉 wrapper 的 transition prop 避免 Animator 用 time.Now 覆盖采样值。
	r.Navigate("/list")
	inst.Update()
	delete(wrapper.Props, "transition")

	// 淡入序列：只改包装节点 opacity，靠产品代码的组透明度作用于整棵子树。
	// 这是"代码原生跑出来"的桌面淡入——不再手动逐节点写 opacity。
	N := 12
	for i := 0; i <= N; i++ {
		p := float64(i) / float64(N)
		a := easeOut(p)
		wrapper.Props["opacity"] = fmt.Sprintf("%.4f", a)
		if err := w.Draw(root); err != nil { fmt.Fprintln(os.Stderr, err); os.Exit(1) }
		name := fmt.Sprintf("%02d-fade.png", i+1)
		savePNG(filepath.Join(outDir, name), w.Pixels())
		fmt.Printf("frame %s wrapper-opacity=%.3f\n", name, a)
	}

	// 结束态
	wrapper.Props["opacity"] = "1"
	_ = w.Draw(root)
	savePNG(filepath.Join(outDir, "99-final.png"), w.Pixels())
	fmt.Println("done ->", outDir)
}
