package rustbackend

import (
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
