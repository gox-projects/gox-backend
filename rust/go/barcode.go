package rustbackend

// 二维码 / 条形码识别（纯 Go，基于 gozxing），供截屏识别二维码、智能擦除等使用。
// 不进 Rust 静态库，避免给所有平台增加体积。

import (
	"image"
	"image/color"

	"github.com/makiuchi-d/gozxing"
	multibarcode "github.com/makiuchi-d/gozxing/multi/qrcode"
	"github.com/makiuchi-d/gozxing/qrcode"
)

// Barcode 为识别出的一个码：格式、文本与四角定位点。
type Barcode struct {
	Format string
	Text   string
	Points []image.Point
}

// DetectBarcodes 检测图中所有二维码（支持一图多码）。无码时返回空切片、nil error。
func DetectBarcodes(img image.Image) ([]Barcode, error) {
	if img == nil || img.Bounds().Empty() {
		return nil, nil
	}
	bmp, err := gozxing.NewBinaryBitmapFromImage(img)
	if err != nil {
		return nil, err
	}
	reader := multibarcode.NewQRCodeMultiReader()
	results, err := reader.DecodeMultipleWithoutHint(bmp)
	if err != nil {
		// gozxing 未找到码时返回 NotFoundException，视为「无码」而非错误
		return nil, nil
	}
	out := make([]Barcode, 0, len(results))
	for _, r := range results {
		b := Barcode{Format: r.GetBarcodeFormat().String(), Text: r.GetText()}
		for _, p := range r.GetResultPoints() {
			b.Points = append(b.Points, image.Pt(int(p.GetX()), int(p.GetY())))
		}
		out = append(out, b)
	}
	return out, nil
}

// RenderQRCode 生成二维码位图（供测试与「生成二维码」功能使用）。
func RenderQRCode(content string, size int) (*image.RGBA, error) {
	if size <= 0 {
		size = 256
	}
	writer := qrcode.NewQRCodeWriter()
	matrix, err := writer.Encode(content, gozxing.BarcodeFormat_QR_CODE, size, size, nil)
	if err != nil {
		return nil, err
	}
	img := image.NewRGBA(image.Rect(0, 0, matrix.GetWidth(), matrix.GetHeight()))
	black := color.RGBA{0, 0, 0, 255}
	white := color.RGBA{255, 255, 255, 255}
	for y := 0; y < img.Bounds().Dy(); y++ {
		for x := 0; x < img.Bounds().Dx(); x++ {
			if matrix.Get(x, y) {
				img.SetRGBA(x, y, black)
			} else {
				img.SetRGBA(x, y, white)
			}
		}
	}
	return img, nil
}
