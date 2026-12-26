//go:build gox_cpui

package rustbackend

// cpui_ffi.go：CPUI CPU 离屏渲染的 cgo 桥接（build tag gox_cpui）。
//
// 主构建不含此文件——gxbackend_rust 静态库默认无 CPUI 桥接
// （rust/rust/Cargo.toml：gox-render-cpu 依赖已摘除，代码 cfg(feature="cpui")
// 休眠），主构建引入 C ABI 引用会在链接时报 undefined reference。
// 使用：静态库以 --features cpui 构建 + go build -tags gox_cpui。

/*
#include <stdlib.h>
#include <stdint.h>

// CPUI CPU Offscreen：同源几何链路 + cpui-render 桥接光栅化（与 DEEIX-AI/cpui 表现一致）。
extern int gx_offscreen_render_scene_cpu(const uint8_t* buf, int len, int w, int h, float dpr, uint8_t* out, int cap);
// CPUI 窗口：同 gx_window_new_ex 签名，末端走 CPUI 光栅 + softbuffer 上屏（无 wgpu surface）。
// 仅在静态库 --features cpui 构建时导出。
extern void* gx_window_new_cpui(int width, int height, const char* title, int decorated, int transparent, int always_on_top, float opacity, int visible);
*/
import "C"

import "unsafe"

func init() {
	// 注入 CPUI 建窗钩子：仅本 build tag 编译时生效。主构建 cpuWindowNew 保持 nil。
	cpuWindowNew = cWindowNewCPUEx
}

// cWindowNewCPUEx 创建 CPUI 后端窗口（CPUI 光栅 + softbuffer 上屏，无 wgpu surface）。
// 参数语义与 cWindowNewEx 完全一致，仅底层 C ABI 不同。
func cWindowNewCPUEx(width, height int, title string, decorated int, transparent, alwaysOnTop bool, opacity float32, visible bool) unsafe.Pointer {
	ct := C.CString(title)
	defer C.free(unsafe.Pointer(ct))
	return C.gx_window_new_cpui(
		C.int(width), C.int(height), ct,
		C.int(decorated),
		cBool(transparent), cBool(alwaysOnTop),
		C.float(opacity), cBool(visible),
	)
}

// offscreenRenderSceneCPU 用同源几何链路 + CPUI CPU 桥接光栅化渲染场景帧。
// 与 offscreenRenderScene 出入参一致：返回 (RGBA8888, 错误码)；错误码 0=成功，
// 2=无 GPU adapter（prepare 仍需 Renderer），其他见 Rust C ABI 注释。
// 与 GPU 版同场景对比可验证 CPUI 桥接表现一致性。
func offscreenRenderSceneCPU(frame []byte, w, h int, dpr float32) ([]byte, int) {
	out := make([]byte, w*h*4)
	var op *C.uint8_t
	if len(out) > 0 {
		op = (*C.uint8_t)(unsafe.Pointer(&out[0]))
	}
	var bp *C.uint8_t
	if len(frame) > 0 {
		bp = (*C.uint8_t)(unsafe.Pointer(&frame[0]))
	}
	rc := int(C.gx_offscreen_render_scene_cpu(
		bp, C.int(len(frame)), C.int(w), C.int(h), C.float(dpr), op, C.int(len(out)),
	))
	if rc != 0 {
		return nil, rc
	}
	return out, 0
}

// OffscreenRenderSceneCPU 是 offscreenRenderSceneCPU 的导出版，供外部工具/对照程序调用。
func OffscreenRenderSceneCPU(frame []byte, w, h int, dpr float32) ([]byte, int) {
	return offscreenRenderSceneCPU(frame, w, h, dpr)
}
