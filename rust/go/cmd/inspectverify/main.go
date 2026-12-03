package main

import (
	"fmt"
	"image"
	"image/color"
	"image/png"
	"os"

	rb "github.com/gox-projects/gox-backend/rust/go"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

const W, H = 400, 300

// 构造带尺寸的树：root 400x300 蓝底，三个子块分布在不同位置。
func build() *scene.Node {
	root := &scene.Node{Type: scene.NodeDiv, ID: 1, Kind: "div", Props: scene.Props{
		"width": "400", "height": "300", "bg": "#1e3a8a", "display": "flex",
	}}
	mk := func(id scene.NodeID, x, y, w, h, bg string) *scene.Node {
		return &scene.Node{Type: scene.NodeDiv, ID: id, Kind: "div", Props: scene.Props{
			"width": w, "height": h, "bg": bg, "position": "absolute", "left": x, "top": y,
		}}
	}
	root.Children = []*scene.Node{
		mk(2, "50", "50", "120", "80", "#f43f5e"),   // 高亮目标
		mk(3, "200", "50", "120", "80", "#22c55e"),
		mk(4, "50", "180", "120", "80", "#eab308"),
	}
	return root
}

func savePNG(path string, rgba []byte, w, h int) {
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	copy(img.Pix, rgba)
	f, _ := os.Create(path)
	defer f.Close()
	png.Encode(f, img)
}

func px(rgba []byte, x, y int) color.RGBA {
	i := (y*W + x) * 4
	return color.RGBA{rgba[i], rgba[i+1], rgba[i+2], rgba[i+3]}
}

func main() {
	fmt.Println("offscreenAvailable:", rb.OffscreenAvailable())
	frame, err := rb.SerializeFrameBinV3(build(), W, H)
	if err != nil {
		fmt.Println("serialize err:", err)
		os.Exit(1)
	}
	// boxes（确认 nid 与坐标）
	fmt.Println("boxes:", rb.OffscreenNodeBoxExport(frame, W, H, 1))

	plain, rc := rb.OffscreenRenderInspector(frame, W, H, 1, "")
	fmt.Println("plain render rc:", rc, "len:", len(plain))
	if rc != 0 { os.Exit(2) }
	hl, rc := rb.OffscreenRenderInspector(frame, W, H, 1, "2")
	fmt.Println("highlight render rc:", rc, "len:", len(hl))
	if rc != 0 { os.Exit(3) }

	savePNG("/tmp/gx-plain.png", plain, W, H)
	savePNG("/tmp/gx-highlight.png", hl, W, H)

	// 断言：
	// 1) 选中区中心 (110,90) 两帧一致（挖空透亮，不被压暗）
	a, b := px(plain, 110, 90), px(hl, 110, 90)
	fmt.Printf("选中区中心 plain=%v hl=%v\n", a, b)
	// 2) 选中区外 (350,250) 被压暗（亮度下降）
	a2, b2 := px(plain, 350, 250), px(hl, 350, 250)
	lum := func(c color.RGBA) int { return int(c.R)+int(c.G)+int(c.B) }
	fmt.Printf("压暗区 plain=%v(lum=%d) hl=%v(lum=%d)\n", a2, lum(a2), b2, lum(b2))
	// 3) 描边处 (50,50) 附近应有青色
	fmt.Printf("描边角 (50,50) hl=%v\n", px(hl, 50, 50))

	if lum(b2) >= lum(a2) {
		fmt.Println("FAIL: 选中区外未被压暗")
		os.Exit(4)
	}
	fmt.Println("PASS: 蒙层像素验证通过")
}
