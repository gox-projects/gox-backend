package rustbackend

// 屏幕/窗口捕获 Go 侧封装（PixPin 类能力的采集地基）。
// Rust 静态库负责各平台原生抓屏，返回 RGBA8；这里转成标准 image.RGBA，
// 供框选截图、贴图、取色、标注、长截图、录屏等上层能力直接消费。

/*
#include <stdlib.h>

// cgo preamble 按文件独立，这里声明本文件消费的 C ABI（定义见 ffi.go）。
extern int         gx_capture_screen_count();
extern char*       gx_capture_screen_list();
extern char*       gx_window_list();
extern void        gx_capture_string_free(char* ptr);
extern int         gx_capture_screen_rgba(int screen_index, int x, int y, int w, int h, unsigned char** out, int* out_w, int* out_h);
extern int         gx_capture_window_rgba(unsigned long long window_id, unsigned char** out, int* out_w, int* out_h);
extern void        gx_capture_buffer_free(unsigned char* ptr, int len);
*/
import "C"

import (
	"bytes"
	"encoding/json"
	"errors"
	"image"
	"image/png"
	"unsafe"
)

// CaptureScreen 描述一台显示器（物理像素坐标）。
type CaptureScreen struct {
	ID          string  `json:"id"`
	Name        string  `json:"name"`
	Bounds      CaptureRect    `json:"bounds"`
	ScaleFactor float64 `json:"scaleFactor"`
	Primary     bool    `json:"primary"`
}

// Rect 为物理像素矩形。
type CaptureRect struct {
	X      int `json:"x"`
	Y      int `json:"y"`
	Width  int `json:"width"`
	Height int `json:"height"`
}

// CaptureWindowInfo 描述一个系统顶层窗口（智能截图 / 窗口贴图用）。
type CaptureWindowInfo struct {
	ID      string `json:"id"` // 平台原生句柄（HWND / CGWindowID / X11 Window）
	X       int    `json:"x"`
	Y       int    `json:"y"`
	Width   int    `json:"width"`
	Height  int    `json:"height"`
	Title   string `json:"title"`
	PID     uint32 `json:"pid"`
	Process string `json:"process"`
}

// CaptureScreens 查询所有显示器（不依赖已创建的 GX 窗口）。
func CaptureScreens() ([]CaptureScreen, error) {
	ptr := C.gx_capture_screen_list()
	if ptr == nil {
		return nil, errors.New("gx_capture_screen_list 失败（无显示服务）")
	}
	defer C.gx_capture_string_free(ptr)
	var out []CaptureScreen
	if err := json.Unmarshal([]byte(C.GoString(ptr)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// ListWindows 查询系统可见顶层窗口（含矩形、标题、进程名）。
func ListWindows() ([]CaptureWindowInfo, error) {
	ptr := C.gx_window_list()
	if ptr == nil {
		return nil, errors.New("gx_window_list 失败（无显示服务）")
	}
	defer C.gx_capture_string_free(ptr)
	var out []CaptureWindowInfo
	if err := json.Unmarshal([]byte(C.GoString(ptr)), &out); err != nil {
		return nil, err
	}
	return out, nil
}

// CaptureScreenRect 抓取虚拟桌面物理坐标区域 (x,y,w,h)；w/h<=0 时抓主屏全屏。
func CaptureScreenRect(x, y, w, h int) (*image.RGBA, error) {
	var out *C.uchar
	var ow, oh C.int
	rc := C.gx_capture_screen_rgba(C.int(0), C.int(x), C.int(y), C.int(w), C.int(h), &out, &ow, &oh)
	if rc != 0 || out == nil || ow <= 0 || oh <= 0 {
		return nil, errors.New("gx_capture_screen_rgba 失败")
	}
	return rgbaFromC(out, int(ow), int(oh), int(ow)*int(oh)*4), nil
}

// CaptureWindow 抓取指定窗口完整内容（id 来自 ListWindows）。
func CaptureWindow(id uint64) (*image.RGBA, error) {
	var out *C.uchar
	var ow, oh C.int
	rc := C.gx_capture_window_rgba(C.ulonglong(id), &out, &ow, &oh)
	if rc != 0 || out == nil || ow <= 0 || oh <= 0 {
		return nil, errors.New("gx_capture_window_rgba 失败")
	}
	return rgbaFromC(out, int(ow), int(oh), int(ow)*int(oh)*4), nil
}

// rgbaFromC 把 Rust 侧 RGBA8 缓冲复制进 Go image.RGBA，并释放 C 缓冲。
func rgbaFromC(ptr *C.uchar, w, h, length int) *image.RGBA {
	defer C.gx_capture_buffer_free(ptr, C.int(length))
	src := unsafe.Slice((*byte)(unsafe.Pointer(ptr)), length)
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	copy(img.Pix, src)
	return img
}

// EncodeCapturePNG 把捕获帧编码为 PNG（供剪贴板 / 保存 / 贴图）。
func EncodeCapturePNG(img image.Image) ([]byte, error) {
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}
