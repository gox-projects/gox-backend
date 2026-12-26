package rustbackend

import (
	"image"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

// TestOCRRealImage 用真实文字位图验证离线 OCR 的识别文本与字符级 bbox。
func TestOCRRealImage(t *testing.T) {
	bin, err := exec.LookPath("convert")
	if err != nil {
		t.Skip("无 ImageMagick convert，跳过")
	}
	if _, err := exec.LookPath("tesseract"); err != nil {
		t.Skip("无 tesseract，跳过")
	}
	dir := t.TempDir()
	p := filepath.Join(dir, "ocr.png")
	if out, err := exec.Command(bin, "-size", "500x80", "xc:white", "-font", "DejaVu-Sans",
		"-pointsize", "34", "-fill", "black", "-annotate", "+10+54", "PIXPIN OCR 2026", p).CombinedOutput(); err != nil {
		t.Fatalf("生成测试图失败: %v %s", err, out)
	}
	f, err := os.Open(p)
	if err != nil {
		t.Fatal(err)
	}
	img, err := png.Decode(f)
	f.Close()
	if err != nil {
		t.Fatal(err)
	}
	res, err := RecognizeText(img, "eng")
	if err != nil {
		t.Fatalf("OCR 失败: %v", err)
	}
	if !strings.Contains(strings.ToUpper(res.Text), "PIXPIN") {
		t.Fatalf("OCR 文本不符: %q", res.Text)
	}
	if len(res.Words) < 3 {
		t.Fatalf("缺少词级 bbox: %+v", res.Words)
	}
	for _, w := range res.Words {
		if w.Box.Width <= 0 || w.Box.Height <= 0 || w.Confidence <= 0 {
			t.Fatalf("词级结果异常: %+v", w)
		}
	}
	if len(res.Lines) == 0 || res.Lines[0].Box.Width <= 0 {
		t.Fatalf("行级结果异常: %+v", res.Lines)
	}
}

// TestOCRSmallLowContrast 用小字号 + 低对比度真实位图验证预处理后的识别率与 bbox 缩放。
func TestOCRSmallLowContrast(t *testing.T) {
	bin, err := exec.LookPath("convert")
	if err != nil {
		t.Skip("无 ImageMagick convert，跳过")
	}
	if _, err := exec.LookPath("tesseract"); err != nil {
		t.Skip("无 tesseract，跳过")
	}
	dir := t.TempDir()
	p := filepath.Join(dir, "small.png")
	// 18pt 深灰字 + 浅灰背景（低对比度），模拟截图里的小字 UI 文本。
	if out, err := exec.Command(bin, "-size", "520x80", "xc:#e8e8e8", "-font", "DejaVu-Sans",
		"-pointsize", "20", "-fill", "#909090", "-annotate", "+12+48", "PIXPIN OCR 2026", p).CombinedOutput(); err != nil {
		t.Fatalf("生成测试图失败: %v %s", err, out)
	}
	f, err := os.Open(p)
	if err != nil {
		t.Fatal(err)
	}
	img, err := png.Decode(f)
	f.Close()
	if err != nil {
		t.Fatal(err)
	}
	res, err := RecognizeText(img, "eng")
	if err != nil {
		t.Fatalf("OCR 失败: %v", err)
	}
	if !strings.Contains(strings.ToUpper(res.Text), "PIXPIN") {
		t.Fatalf("低对比小字未识别: %q", res.Text)
	}
	// 放大 2x 后 bbox 必须缩回原图 520x80 坐标系，不得溢出。
	for _, w := range res.Words {
		if w.Box.X < 0 || w.Box.Y < 0 || w.Box.X+w.Box.Width > 520 || w.Box.Y+w.Box.Height > 80 {
			t.Fatalf("bbox 未正确缩回原图坐标: %+v", w)
		}
	}
}

func TestOCRPreprocessUpscale(t *testing.T) {
	img, scale := preprocessOCRImage(image.NewRGBA(image.Rect(0, 0, 40, 20)))
	if scale != ocrUpscale || img.Bounds().Dx() != 80 || img.Bounds().Dy() != 40 {
		t.Fatalf("预处理放大异常: scale=%v bounds=%v", scale, img.Bounds())
	}
	// 超大图应自动收敛放大倍数，不超上限。
	big, s2 := preprocessOCRImage(image.NewRGBA(image.Rect(0, 0, 3000, 100)))
	if s2 >= ocrUpscale || big.Bounds().Dx() > ocrMaxDimension {
		t.Fatalf("超大图放大未收敛: scale=%v w=%d", s2, big.Bounds().Dx())
	}
}
