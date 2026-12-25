package rustbackend

import (
	"image"
	"image/color"
	"os"
	"os/exec"
	"strings"
	"testing"
)

func TestFiltersAndAnnotationsEndToEnd(t *testing.T) {
	if os.Getenv("DISPLAY") == "" {
		t.Skip("无 DISPLAY，跳过真实抓屏 + 编辑链路测试")
	}
	if _, err := exec.LookPath("xsetroot"); err != nil {
		t.Skip("无 xsetroot，跳过")
	}
	orig, _ := exec.Command("xsetroot", "-query").Output()
	defer func() {
		if s := string(orig); s != "" {
			_ = exec.Command("xsetroot", "-solid", s).Run()
		}
	}()
	if out, err := exec.Command("xsetroot", "-solid", "#ff0000").CombinedOutput(); err != nil {
		t.Fatalf("xsetroot: %v %s", err, out)
	}
	var img *image.RGBA
	for i := 0; i < 20; i++ {
		img, _ = CaptureScreenRect(0, 0, 64, 64)
		if img != nil && img.RGBAAt(32, 32).R > 240 {
			break
		}
	}
	if img == nil {
		t.Fatal("真实抓屏失败")
	}
	hex, err := ColorAt(img, 32, 32, ColorHex)
	if err != nil || hex != "#FF0000" {
		t.Fatalf("取色期望 #FF0000，实际 %q err=%v", hex, err)
	}
	hsl, err := ColorAt(img, 32, 32, ColorHSL)
	if err != nil || !strings.HasPrefix(hsl, "hsl(0, 100%, 50%)") {
		t.Fatalf("HSL 取色异常: %q err=%v", hsl, err)
	}
	parsed, err := ParseColor("#00ff00")
	if err != nil || parsed != (color.RGBA{R: 0, G: 255, B: 0, A: 255}) {
		t.Fatalf("ParseColor 异常: %+v err=%v", parsed, err)
	}
	// 聚光灯：把中心 10x10 之外压暗一半
	if err := ApplyFilter(img, image.Rect(27, 27, 37, 37), FilterSpotlight, 0.5); err != nil {
		t.Fatalf("聚光灯失败: %v", err)
	}
	if c := img.RGBAAt(0, 0); c.R > 140 {
		t.Fatalf("聚光灯区域外应被压暗，实际 %+v", c)
	}
	if c := img.RGBAAt(32, 32); c.R < 240 {
		t.Fatalf("聚光灯区域内应保持原亮度，实际 %+v", c)
	}
	// 几何标注：在中心画一个绿色实心矩形
	if err := DrawAnnotations(img, `[{"type":"rect","x":30,"y":30,"width":5,"height":5,"color":"#00ff00","stroke":2,"fill":true}]`); err != nil {
		t.Fatalf("标注失败: %v", err)
	}
	if c := img.RGBAAt(32, 32); c.G < 240 {
		t.Fatalf("标注绿色矩形应覆盖中心像素，实际 %+v", c)
	}
	pngBytes, err := EncodeCapturePNG(img)
	if err != nil || len(pngBytes) < 100 {
		t.Fatalf("PNG 编码失败: %v", err)
	}
}
