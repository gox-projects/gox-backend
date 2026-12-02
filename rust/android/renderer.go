//go:build android

package androidbackend

// V2 渲染内核的 cgo 绑定：gx_android_* C ABI（定义见 rust/rust/src/android_abi.rs）。
//
// 迁移到 Kotlin 薄宿主后，ANativeWindow* 由 Kotlin 侧经 JNI 从 Surface 取得并
// 直接传入（不再用 x/mobile 的 RunOnJVM + 反射链）。本包只负责把该指针与
// 物理尺寸/DPR 转交 Rust C ABI，不持有 JavaVM、不做任何 JNI 反射。

/*
#cgo LDFLAGS: -lgxbackend_rust -ldl -lm -llog -landroid -lc++_static -lc++abi
#cgo android,arm64 LDFLAGS: -L${SRCDIR}/../rust/target/aarch64-linux-android/release
#cgo android,amd64 LDFLAGS: -L${SRCDIR}/../rust/target/x86_64-linux-android/release
#include <stdlib.h>
#include <stdint.h>

extern void*       gx_android_new(void* native_window, int width, int height, float dpr);
extern int         gx_android_apply(void* host, const unsigned char* buf, int len);
extern int         gx_android_render(void* host);
extern int         gx_android_resize(void* host, int width, int height, float dpr);
extern int         gx_android_set_window(void* host, void* native_window, int width, int height);
extern void        gx_android_destroy(void* host);
extern const char* gx_android_version();
extern const char* gx_android_diag();
extern char*       gx_android_frame_meta(void* host);
extern void        gx_android_meta_free(char* ptr);
*/
import "C"

import (
	"errors"
	"fmt"
	"unsafe"
)

// renderer 持有 Rust 渲染宿主句柄。零值 = 未初始化（surface 未就绪）。
type renderer struct {
	host     unsafe.Pointer
	physW    int
	physH    int
	inited   bool
	fails    int
	disabled bool // V2 连续渲染失败后置位：永久禁用 V2，给上层明确错误
	// lastErr 记录最近一次 V2 初始化/渲染失败的确切原因，供诊断弹窗展示。
	lastErr string
	// initTries 统计 V2 初始化尝试次数（迁移后无反射链，失败原因来自 C ABI）。
	initTries int
}

var v2r renderer

// clipboardSink 由装配层注入（JNI upcall 到 Kotlin ClipboardManager）。
// 迁移后不再用 RunOnJVM 直接调 JNI——反向通信统一走 JNI 桥适配层。
type clipboardSink func(string)

var gClipboard clipboardSink

// SetClipboard 注入文本复制回调（Kotlin 侧系统剪贴板）。
func SetClipboard(fn clipboardSink) { gClipboard = fn }

// CopyToClipboard 把文本交给注入的 Kotlin 剪贴板回调。
func CopyToClipboard(text string) error {
	if text == "" {
		return errors.New("空文本")
	}
	if gClipboard == nil {
		return errors.New("剪贴板通道未注入（Kotlin 宿主未初始化）")
	}
	gClipboard(text)
	return nil
}

// Version 返回 C ABI 版本串（空串表示静态库缺失/符号不符）。
func Version() string {
	p := C.gx_android_version()
	if p == nil {
		return ""
	}
	return C.GoString(p)
}

// Diag 主动探测 GPU 能力，返回可读诊断串。
func Diag() string {
	p := C.gx_android_diag()
	if p == nil {
		return "gx_android_diag 返回空（静态库缺失或符号不符）"
	}
	return C.GoString(p)
}

// v2New 在 surface 就绪时构造 Rust 渲染宿主。nativeWindow 由 Kotlin 经 JNI 直传。
// dpr = 物理像素/逻辑点，用于字形栅格化与几何 hiDPI 缩放。
func v2New(nativeWindow unsafe.Pointer, w, h int, dpr float32) error {
	if nativeWindow == nil || w <= 0 || h <= 0 {
		v2r.lastErr = fmt.Sprintf("非法参数: nativeWindow=%p phys=%dx%d", nativeWindow, w, h)
		return fmt.Errorf("v2New: %s", v2r.lastErr)
	}
	if v2r.inited {
		v2Destroy()
	}
	v2r.initTries++
	host := C.gx_android_new(nativeWindow, C.int(w), C.int(h), C.float(dpr))
	if host == nil {
		v2r.lastErr = fmt.Sprintf("gx_android_new(phys=%dx%d dpr=%.2f) 返回 NULL：wgpu 初始化失败（详见 GPU probe / panic 日志）", w, h, dpr)
		return fmt.Errorf("gx_android_new: wgpu 初始化失败")
	}
	v2r.host, v2r.physW, v2r.physH, v2r.inited = host, w, h, true
	v2r.lastErr = ""
	return nil
}

func v2SetWindow(nativeWindow unsafe.Pointer, w, h int, dpr float32) error {
	if !v2r.inited {
		return v2New(nativeWindow, w, h, dpr)
	}
	if nativeWindow == nil {
		return fmt.Errorf("v2SetWindow: 空 ANativeWindow")
	}
	if rc := C.gx_android_set_window(v2r.host, nativeWindow, C.int(w), C.int(h)); rc != 0 {
		return fmt.Errorf("gx_android_set_window rc=%d", rc)
	}
	// surface 重建后同步 dpr（set_window 复用同一 provider，dpr 经 resize 更新）。
	C.gx_android_resize(v2r.host, C.int(w), C.int(h), C.float(dpr))
	v2r.physW, v2r.physH = w, h
	return nil
}

func v2Resize(w, h int, dpr float32) {
	if !v2r.inited || w <= 0 || h <= 0 {
		return
	}
	C.gx_android_resize(v2r.host, C.int(w), C.int(h), C.float(dpr))
	v2r.physW, v2r.physH = w, h
}

func v2Apply(data []byte) error {
	if !v2r.inited {
		return fmt.Errorf("v2: 渲染器未就绪")
	}
	if len(data) == 0 {
		return nil
	}
	rc := C.gx_android_apply(v2r.host, (*C.uchar)(unsafe.Pointer(&data[0])), C.int(len(data)))
	if rc != 0 {
		return fmt.Errorf("gx_android_apply rc=%d", rc)
	}
	return nil
}

func v2Render() error {
	if !v2r.inited {
		return fmt.Errorf("v2: 渲染器未就绪")
	}
	if rc := C.gx_android_render(v2r.host); rc != 0 {
		v2r.fails++
		// 连续失败超过阈值：判定 V2 渲染内核在本机不可用，永久禁用并给上层
		// 明确错误（迁移后无 GLES 回退，宁可显示错误也不静默黑屏）。
		if v2r.fails == maxV2Fails {
			fmt.Printf("[androidbackend] V2 连续渲染失败 %d 次，禁用 V2（本机无可用 GPU present 路径）\n", v2r.fails)
			v2r.disabled = true
			v2r.lastErr = fmt.Sprintf("gx_android_render 连续失败 %d 次（rc=%d）：本机 GPU present 不可用", v2r.fails, rc)
			v2Destroy()
		}
		if v2r.fails == 1 || v2r.fails%120 == 0 {
			return fmt.Errorf("gx_android_render rc=%d（连续 %d 次）", rc, v2r.fails)
		}
		return nil
	}
	v2r.fails = 0
	return nil
}

const maxV2Fails = 12

func v2Destroy() {
	if v2r.inited {
		C.gx_android_destroy(v2r.host)
		v2r.host, v2r.inited = nil, false
	}
}

func v2Ready() bool    { return v2r.inited && !v2r.disabled }
func v2Disabled() bool { return v2r.disabled }

// V2InitTries 返回 V2 初始化尝试次数（诊断用）。
func V2InitTries() int { return v2r.initTries }

// v2ResetForNewSurface 在 surface 重建时调用：给 V2 一次全新机会
// （清除禁用/失败计数），因为新 surface 可能已恢复可用。
func v2ResetForNewSurface() {
	v2r.disabled = false
	v2r.fails = 0
	v2r.lastErr = ""
}

// V2LastErr 返回最近一次 V2 失败原因（诊断弹窗/角标用）。
func V2LastErr() string { return v2r.lastErr }

// frameMeta 从 V2 渲染宿主导出最近一帧的命中盒与实测尺寸（只读、零成本视图）。
// 取代旧 Skia 整树 CPU 光栅化：命中框与真实渲染同源（同一份 display 布局盒）。
// 返回的 C 串经 GoString 拷贝后立即释放；渲染器未就绪时返回空串。
func frameMeta() string {
	if !v2r.inited || v2r.host == nil {
		return ""
	}
	p := C.gx_android_frame_meta(v2r.host)
	if p == nil {
		return ""
	}
	s := C.GoString(p)
	C.gx_android_meta_free(p)
	return s
}
