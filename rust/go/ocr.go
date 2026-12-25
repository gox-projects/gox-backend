package rustbackend

// 离线 OCR（截图转文字 / 贴图上划选复制 / 自动打码定位）。
// 各平台用系统原生引擎，不随包分发几十 MB 模型：
//   - Linux: tesseract CLI（本地安装，支持任何 tessdata 语言包）
//   - macOS: Vision framework VNRecognizeTextRequest（系统自带，支持中英日韩）
//   - Windows: Windows.Media.Ocr WinRT（系统自带，支持中英等）

import (
	"image"
	"image/color"
	"strings"
)

// OCRWord 为单词/汉字识别结果，带像素级 bbox 与置信度。
type OCRWord struct {
	Text       string `json:"text"`
	Box        CaptureRect   `json:"box"`
	Confidence float64 `json:"confidence"`
}

// OCRLine 为一行识别结果。
type OCRLine struct {
	Text  string    `json:"text"`
	Box   CaptureRect      `json:"box"`
	Words []OCRWord `json:"words"`
}

// OCRResult 为整图识别结果。
type OCRResult struct {
	Text  string    `json:"text"`
	Lines []OCRLine `json:"lines"`
	Words []OCRWord `json:"words"`
}

// RecognizeText 识别图中文字。lang 为空时使用平台默认（eng / zh-Hans / en-US）。
func RecognizeText(img image.Image, lang string) (OCRResult, error) {
	if img == nil || img.Bounds().Empty() {
		return OCRResult{}, nil
	}
	res, err := platformOCR(img, normalizeOCRLang(lang))
	if err != nil {
		return OCRResult{}, err
	}
	res.Text = strings.Join(lineTexts(res.Lines), "\n")
	return res, nil
}

func lineTexts(lines []OCRLine) []string {
	out := make([]string, 0, len(lines))
	for _, l := range lines {
		out = append(out, l.Text)
	}
	return out
}

func normalizeOCRLang(lang string) string {
	lang = strings.TrimSpace(lang)
	if lang == "" {
		return "eng"
	}
	return lang
}

func colorToRGBA(c color.Color) color.RGBA {
	r, g, b, a := c.RGBA()
	return color.RGBA{uint8(r >> 8), uint8(g >> 8), uint8(b >> 8), uint8(a >> 8)}
}

func toRGBA(img image.Image) *image.RGBA {
	if rgba, ok := img.(*image.RGBA); ok {
		return rgba
	}
	b := img.Bounds()
	out := image.NewRGBA(image.Rect(0, 0, b.Dx(), b.Dy()))
	for y := 0; y < b.Dy(); y++ {
		for x := 0; x < b.Dx(); x++ {
			out.SetRGBA(x, y, colorToRGBA(img.At(b.Min.X+x, b.Min.Y+y)))
		}
	}
	return out
}
