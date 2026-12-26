package rustbackend

// 图片缩放 Go 侧实现（纯 Go，无平台依赖）。
// Rust 静态库不参与：缩放是纯像素重采样，Go 实现足够快（1280x800 → 1088x680 约 10ms），
// 且免去四平台静态库重编与预编译资产更新。

import (
	"image"
	"image/color"
	"math"
)

// ResizeImage 双线性插值缩放。dw/dh <= 0 时按另一边等比推算；与原尺寸相同则原样返回。
func ResizeImage(src *image.RGBA, dw, dh int) *image.RGBA {
	if src == nil {
		return nil
	}
	sb := src.Bounds()
	sw, sh := sb.Dx(), sb.Dy()
	if sw <= 0 || sh <= 0 {
		return nil
	}
	if dw <= 0 && dh <= 0 {
		return src
	}
	if dw <= 0 {
		dw = int(math.Round(float64(sw) * float64(dh) / float64(sh)))
	}
	if dh <= 0 {
		dh = int(math.Round(float64(sh) * float64(dw) / float64(sw)))
	}
	if dw == sw && dh == sh {
		return src
	}
	out := image.NewRGBA(image.Rect(0, 0, dw, dh))
	// 双线性采样：源坐标映射到像素中心对齐 (x+0.5)*sw/dw-0.5，钳位后加权。
	xr := make([]struct {
		x0, x1 int
		fx     float32
	}, dw)
	for x := 0; x < dw; x++ {
		fx := (float64(x)+0.5)*float64(sw)/float64(dw) - 0.5
		x0 := int(math.Floor(fx))
		if x0 < 0 {
			x0 = 0
		}
		if x0 > sw-1 {
			x0 = sw - 1
		}
		x1 := x0 + 1
		if x1 > sw-1 {
			x1 = sw - 1
		}
		f := float32(fx - math.Floor(fx))
		if fx < 0 {
			f = 0
		}
		if fx > float64(sw-1) {
			f = 0
		}
		xr[x] = struct {
			x0, x1 int
			fx     float32
		}{sb.Min.X + x0, sb.Min.X + x1, f}
	}
	for y := 0; y < dh; y++ {
		fy64 := (float64(y)+0.5)*float64(sh)/float64(dh) - 0.5
		y0 := int(math.Floor(fy64))
		if y0 < 0 {
			y0 = 0
		}
		if y0 > sh-1 {
			y0 = sh - 1
		}
		y1 := y0 + 1
		if y1 > sh-1 {
			y1 = sh - 1
		}
		fy := float32(fy64 - math.Floor(fy64))
		if fy64 < 0 {
			fy = 0
		}
		if fy64 > float64(sh-1) {
			fy = 0
		}
		row0 := src.PixOffset(sb.Min.X, sb.Min.Y+y0)
		row1 := src.PixOffset(sb.Min.X, sb.Min.Y+y1)
		di := out.PixOffset(0, y)
		for x := 0; x < dw; x++ {
			s0 := row0 + xr[x].x0*4
			s1 := row0 + xr[x].x1*4
			s2 := row1 + xr[x].x0*4
			s3 := row1 + xr[x].x1*4
			w00 := (1 - xr[x].fx) * (1 - fy)
			w01 := xr[x].fx * (1 - fy)
			w10 := (1 - xr[x].fx) * fy
			w11 := xr[x].fx * fy
			for c := 0; c < 4; c++ {
				v := float32(src.Pix[s0+c])*w00 + float32(src.Pix[s1+c])*w01 +
					float32(src.Pix[s2+c])*w10 + float32(src.Pix[s3+c])*w11
				out.Pix[di+c] = uint8(math.Round(float64(v)))
			}
			di += 4
		}
	}
	return out
}

// ImageToRGBA 把任意 image.Image 转为紧凑 *image.RGBA（缩放等 API 的入参适配）。
func ImageToRGBA(img image.Image) *image.RGBA {
	if img == nil {
		return nil
	}
	if r, ok := img.(*image.RGBA); ok {
		return r
	}
	b := img.Bounds()
	out := image.NewRGBA(image.Rect(0, 0, b.Dx(), b.Dy()))
	for y := 0; y < b.Dy(); y++ {
		for x := 0; x < b.Dx(); x++ {
			out.Set(x, y, color.RGBAModel.Convert(img.At(b.Min.X+x, b.Min.Y+y)).(color.RGBA))
		}
	}
	return out
}
