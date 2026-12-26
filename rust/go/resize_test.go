package rustbackend

import (
	"image"
	"image/color"
	"testing"
)

func TestResizeImageBilinear(t *testing.T) {
	// 2x2 渐变图放大到 4x4：角点颜色应保持，中心为过渡值
	src := image.NewRGBA(image.Rect(0, 0, 2, 2))
	src.Set(0, 0, color.RGBA{0, 0, 0, 255})
	src.Set(1, 0, color.RGBA{100, 0, 0, 255})
	src.Set(0, 1, color.RGBA{0, 100, 0, 255})
	src.Set(1, 1, color.RGBA{100, 100, 0, 255})

	out := ResizeImage(src, 4, 4)
	if out.Bounds().Dx() != 4 || out.Bounds().Dy() != 4 {
		t.Fatalf("尺寸错误: %v", out.Bounds())
	}
	c00 := out.At(0, 0).(color.RGBA)
	c33 := out.At(3, 3).(color.RGBA)
	if c00.R != 0 || c33.R != 100 {
		t.Fatalf("角点颜色失真: %v %v", c00, c33)
	}
	// 中心 (1,1) 应为 ~25 (0 与 100 的过渡)
	cm := out.At(1, 1).(color.RGBA)
	if cm.R < 15 || cm.R > 40 {
		t.Fatalf("过渡值异常: %v", cm)
	}
}

func TestResizeImageIdentityAndEquiv(t *testing.T) {
	src := image.NewRGBA(image.Rect(0, 0, 8, 6))
	for i := range src.Pix {
		src.Pix[i] = uint8(i * 7)
	}
	if got := ResizeImage(src, 8, 6); got != src {
		t.Fatal("同尺寸应原样返回")
	}
	got := ResizeImage(src, 16, 12)
	if got.Bounds().Dx() != 16 || got.Bounds().Dy() != 12 {
		t.Fatalf("等比错误: %v", got.Bounds())
	}
	// 单边传 0 应自动等比推算
	if got := ResizeImage(src, 0, 12); got.Bounds().Dx() != 16 {
		t.Fatalf("单边推算错误: %v", got.Bounds())
	}
	if ResizeImage(nil, 4, 4) != nil {
		t.Fatal("nil 输入应返回 nil")
	}
}
