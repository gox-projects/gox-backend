package rustbackend

import (
	"image"
	"image/color"
	"testing"
)

func TestQRCodeRoundTrip(t *testing.T) {
	const payload = "https://example.com/pixpin?a=1"
	img, err := RenderQRCode(payload, 220)
	if err != nil {
		t.Fatalf("生成二维码失败: %v", err)
	}
	found, err := DetectBarcodes(img)
	if err != nil {
		t.Fatalf("识别失败: %v", err)
	}
	if len(found) != 1 || found[0].Text != payload {
		t.Fatalf("识别结果不符: %+v", found)
	}
	if len(found[0].Points) < 3 {
		t.Fatalf("缺少定位点: %+v", found[0].Points)
	}
}

func TestQRCodeMultipleInOneImage(t *testing.T) {
	a, err := RenderQRCode("PIXPIN-ALPHA", 180)
	if err != nil { t.Fatal(err) }
	b, err := RenderQRCode("PIXPIN-BETA", 180)
	if err != nil { t.Fatal(err) }
	// 加白边 quiet zone 后水平拼接
	canvas := image.NewRGBA(image.Rect(0, 0, 480, 240))
	for y := 0; y < 240; y++ {
		for x := 0; x < 480; x++ {
			canvas.SetRGBA(x, y, color.RGBA{255, 255, 255, 255})
		}
	}
	blit(canvas, a, 30, 30)
	blit(canvas, b, 270, 30)
	found, err := DetectBarcodes(canvas)
	if err != nil {
		t.Fatalf("识别失败: %v", err)
	}
	if len(found) != 2 {
		t.Fatalf("期望识别 2 个二维码，实际 %d: %+v", len(found), found)
	}
}

func blit(dst *image.RGBA, src *image.RGBA, ox, oy int) {
	for y := 0; y < src.Bounds().Dy(); y++ {
		for x := 0; x < src.Bounds().Dx(); x++ {
			dst.SetRGBA(ox+x, oy+y, src.RGBAAt(x, y))
		}
	}
}
