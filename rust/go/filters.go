package rustbackend

// 取色 / 滤镜 / 几何标注 Go 侧封装，消费 Rust 纯像素算法。

/*
#include <stdlib.h>
extern char*       gx_color_at(const unsigned char* rgba, int w, int h, int x, int y, int fmt);
extern void        gx_capture_string_free(char* ptr);
extern int         gx_color_parse(const char* text, int* out_r, int* out_g, int* out_b);
extern int         gx_filter_apply(unsigned char* rgba, int w, int h, int kind, int x, int y, int rw, int rh, float param);
extern int         gx_annotate_draw(unsigned char* rgba, int w, int h, const char* shapes_json);
extern int         gx_annotate_text_draw(unsigned char* rgba, int w, int h, int x, int y, const char* text, float font_size, const char* color, const char* bg);
extern int         gx_annotate_badge_draw(unsigned char* rgba, int w, int h, int cx, int cy, float radius, int num, const char* color, const char* text_color);
*/
import "C"

import (
	"errors"
	"image"
	"image/color"
	"unsafe"
)

// 取色格式（与 Rust pixpin_filters.rs 对齐）。
const (
	ColorHex  = 0 // #RRGGBB
	ColorRGB  = 1 // rgb(r, g, b)
	ColorHSL  = 2 // hsl(h, s%, l%)
	ColorHSV  = 3 // hsv(h, s%, v%)
	ColorRGBA = 4 // rgba(r, g, b, a)
)

// 滤镜类型。
const (
	FilterMosaic     = 0 // param = 块大小
	FilterBlur       = 1 // param = 模糊半径
	FilterSpotlight  = 2 // param = 区域外压暗度 0..1
)

// ColorAt 取 (x,y) 像素颜色并按 fmt 格式化；越界返回错误。
func ColorAt(img *image.RGBA, x, y, fmt int) (string, error) {
	if img == nil {
		return "", errors.New("nil image")
	}
	w, h := img.Bounds().Dx(), img.Bounds().Dy()
	if x < 0 || y < 0 || x >= w || y >= h {
		return "", errors.New("取色坐标越界")
	}
	p := tightPixels(img)
	defer releaseTight(p, img)
	ptr := C.gx_color_at((*C.uchar)(unsafe.Pointer(&p[0])), C.int(w), C.int(h), C.int(x), C.int(y), C.int(fmt))
	if ptr == nil {
		return "", errors.New("gx_color_at 失败")
	}
	defer C.gx_capture_string_free(ptr)
	return C.GoString(ptr), nil
}

// ParseColor 解析 #RGB/#RRGGBB/rgb()/hsl() 为 RGBA（alpha 恒 255）。
func ParseColor(s string) (color.RGBA, error) {
	cs := C.CString(s)
	defer C.free(unsafe.Pointer(cs))
	var r, g, b C.int
	if C.gx_color_parse(cs, &r, &g, &b) != 0 {
		return color.RGBA{}, errors.New("无法解析颜色: " + s)
	}
	return color.RGBA{R: uint8(r), G: uint8(g), B: uint8(b), A: 255}, nil
}

// ApplyFilter 对 img 的 rect 区域原地应用滤镜（kind / param 见常量）。
func ApplyFilter(img *image.RGBA, rect image.Rectangle, kind int, param float32) error {
	if img == nil {
		return errors.New("nil image")
	}
	w, h := img.Bounds().Dx(), img.Bounds().Dy()
	r := rect.Intersect(image.Rect(0, 0, w, h))
	if r.Empty() {
		return nil
	}
	p := tightPixels(img)
	defer releaseTight(p, img)
	rc := C.gx_filter_apply(
		(*C.uchar)(unsafe.Pointer(&p[0])), C.int(w), C.int(h), C.int(kind),
		C.int(r.Min.X), C.int(r.Min.Y), C.int(r.Dx()), C.int(r.Dy()), C.float(param),
	)
	if rc != 0 {
		return errors.New("gx_filter_apply 失败")
	}
	return nil
}

// DrawAnnotations 在 img 上绘制几何标注 JSON（type: rect/ellipse/line/arrow/brush）。
func DrawAnnotations(img *image.RGBA, shapesJSON string) error {
	if img == nil {
		return errors.New("nil image")
	}
	w, h := img.Bounds().Dx(), img.Bounds().Dy()
	p := tightPixels(img)
	defer releaseTight(p, img)
	cs := C.CString(shapesJSON)
	defer C.free(unsafe.Pointer(cs))
	if C.gx_annotate_draw((*C.uchar)(unsafe.Pointer(&p[0])), C.int(w), C.int(h), cs) != 0 {
		return errors.New("gx_annotate_draw 失败")
	}
	return nil
}

// DrawTextAnnot 在 img 上绘制一行文字标注（x/y 为文字左上角；bg 非空垫背景色块）。
// 走 resvg 系统字体栅格化，中文/Emoji 皆可用。
func DrawTextAnnot(img *image.RGBA, x, y int, text string, size float64, colorHex, bg string) error {
	if img == nil {
		return errors.New("nil image")
	}
	w, h := img.Bounds().Dx(), img.Bounds().Dy()
	p := tightPixels(img)
	defer releaseTight(p, img)
	cs := C.CString(text)
	defer C.free(unsafe.Pointer(cs))
	cc := C.CString(colorHex)
	defer C.free(unsafe.Pointer(cc))
	cb := C.CString(bg)
	defer C.free(unsafe.Pointer(cb))
	if C.gx_annotate_text_draw((*C.uchar)(unsafe.Pointer(&p[0])), C.int(w), C.int(h),
		C.int(x), C.int(y), cs, C.float(size), cc, cb) != 0 {
		return errors.New("gx_annotate_text_draw 失败")
	}
	return nil
}

// DrawBadgeAnnot 在 img 上绘制序号徽章（填充圆 + 居中数字）。
func DrawBadgeAnnot(img *image.RGBA, cx, cy, radius float64, num int, colorHex, textColor string) error {
	if img == nil {
		return errors.New("nil image")
	}
	w, h := img.Bounds().Dx(), img.Bounds().Dy()
	p := tightPixels(img)
	defer releaseTight(p, img)
	cc := C.CString(colorHex)
	defer C.free(unsafe.Pointer(cc))
	ct := C.CString(textColor)
	defer C.free(unsafe.Pointer(ct))
	if C.gx_annotate_badge_draw((*C.uchar)(unsafe.Pointer(&p[0])), C.int(w), C.int(h),
		C.int(cx), C.int(cy), C.float(radius), C.int(num), cc, ct) != 0 {
		return errors.New("gx_annotate_badge_draw 失败")
	}
	return nil
}

// tightPixels 返回紧凑 RGBA 缓冲；如 image.RGBA 的 stride 非 width*4，
// 先复制成紧凑缓冲，releaseTight 负责写回。
func tightPixels(img *image.RGBA) []byte {
	w, h := img.Bounds().Dx(), img.Bounds().Dy()
	need := w * h * 4
	if img.Stride == w*4 && len(img.Pix) >= need {
		return img.Pix[:need]
	}
	p := make([]byte, need)
	for y := 0; y < h; y++ {
		copy(p[y*w*4:(y+1)*w*4], img.Pix[y*img.Stride:y*img.Stride+w*4])
	}
	return p
}

func releaseTight(p []byte, img *image.RGBA) {
	if &p[0] == &img.Pix[0] {
		return
	}
	w, h := img.Bounds().Dx(), img.Bounds().Dy()
	for y := 0; y < h; y++ {
		copy(img.Pix[y*img.Stride:y*img.Stride+w*4], p[y*w*4:(y+1)*w*4])
	}
}
