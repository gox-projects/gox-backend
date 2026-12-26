package rustbackend

/*
#cgo CFLAGS: -I${SRCDIR}/../rust/target/release
// 非 android 平台按 GOOS 分支：mingw 没有 libdl（dl* 由 kernel32 提供），
// Windows 下 -ldl 会让 ld 直接报 cannot find -ldl；macOS libdl 是 libSystem
// 别名，-ldl 可留可去，这里统一去掉保持简单。
// Linux 托盘/菜单（muda + tray-icon）依赖 GTK3；winit 本身也依赖 GTK3，
// 这里显式声明链接（桌面应用的既有运行时依赖，非新增）。
#cgo linux,!android pkg-config: gtk+-3.0
#cgo linux,!android LDFLAGS: -L${SRCDIR}/../rust/target/release -lgxbackend_rust -lX11 -lXtst -lpthread -ldl -lm
#cgo darwin,!android LDFLAGS: -L${SRCDIR}/../rust/target/release -lgxbackend_rust -lpthread -lm -framework CoreGraphics -framework CoreFoundation -framework Carbon -framework AppKit -framework Metal -framework CoreVideo -framework QuartzCore -framework CoreText -framework IOKit
// -lwinmm：Windows 音频改用 waveOut（src/audio_output_win.rs）播放 ffmpeg
// 解码出的 s16le PCM；新版 ffmpeg 已移除 wasapi 输出设备，故直连系统 winmm。
// -limm32/-ldwmapi/-lntdll：gnu target 编译的 Rust std 引用了 Imm/Dwm/Nt 系列系统符号，
// 需显式链接（msvc target 下由 CRT 隐含带入，gnu target 必须显式声明）。
#cgo windows LDFLAGS: -L${SRCDIR}/../rust/target/release -lgxbackend_rust -lpthread -lm -lwinmm -limm32 -ldwmapi -lntdll -luser32 -lgdi32
#cgo android LDFLAGS: -lgxbackend_rust -ldl -lm -llog -landroid
#cgo android,arm64 LDFLAGS: -L${SRCDIR}/../../rust/rust/target/aarch64-linux-android/release
#cgo android,amd64 LDFLAGS: -L${SRCDIR}/../../rust/rust/target/x86_64-linux-android/release
#include <stdlib.h>
#include <stdint.h>

typedef void (*gx_event_cb)(const char* json, void* ctx);

extern void*       gx_window_new(int width, int height, const char* title);
extern void*       gx_window_new_ex(int width, int height, const char* title, int decorated, int transparent, int always_on_top, float opacity, int visible);
extern int         gx_window_ctl_set_visible(void* handle, int on);
extern int         gx_window_draw(void* handle, const uint8_t* buf, int len);
extern int         gx_window_take_fullsync(void* handle);
extern void        gx_window_set_event_cb(void* handle, gx_event_cb cb, void* ctx);
extern int         gx_window_pump(void* handle);
extern void        gx_window_close(void* handle);
extern void        gx_window_destroy(void* handle);
extern int         gx_window_set_vsync(void* handle, int mode);
extern int         gx_window_set_mouse_passthrough(void* handle, int enabled);
extern int         gx_window_set_ime_allowed(void* handle, int on);
extern int         gx_window_set_ime_cursor_area(void* handle, float x, float y, float w, float h);
extern void        gx_drag_set_payload(const char* payload);
extern char*       gx_drag_get_payload();
extern void        gx_drag_payload_free(char* ptr);
extern int         gx_window_get_vsync(void* handle);
extern const char* gx_window_version();
extern char* gx_window_debug_info(void* handle);
extern void gx_window_debug_free(char* ptr);
extern char* gx_video_state(const char* node_id);
extern char* gx_audio_state(const char* node_id);
extern char* gx_window_perf_info(void* handle, unsigned int limit);
extern char* gx_window_mem_info(void* handle, unsigned int limit);
// Inspector 蒙层（gxinspect 联动调试）。
extern int gx_window_inspector_set(void* handle, const char* node_id);
extern int gx_window_inspector_clear(void* handle);
extern int gx_window_repaint_flash(void* handle, int on);
extern char* gx_window_node_props(void* handle, const char* node_id);
extern int gx_window_set_prop(void* handle, const char* node_id, const char* key, const char* value);
extern int gx_window_clear_prop(void* handle, const char* node_id, const char* key);
extern int gx_window_clear_all_props(void* handle);
extern char* gx_clipboard_get();
extern void gx_clipboard_free(char* ptr);
extern int gx_clipboard_set(const char* text);
// ---- platform 桌面能力（gox-core/platform 契约的原生层）----
extern int  gx_window_ctl_set_title(void* handle, const char* title);
extern int  gx_window_ctl_set_size(void* handle, int width, int height);
extern int  gx_window_ctl_set_position(void* handle, int x, int y);
extern int  gx_window_ctl_get_bounds(void* handle, int* out);
extern int  gx_window_ctl_maximize(void* handle);
extern int  gx_window_ctl_minimize(void* handle);
extern int  gx_window_ctl_restore(void* handle);
extern int  gx_window_ctl_set_fullscreen(void* handle, int on);
extern int  gx_window_ctl_center(void* handle);
extern int  gx_clipboard_get_image(unsigned char** out, int* out_len);
extern void gx_clipboard_image_free(unsigned char* ptr, int len);
extern int  gx_clipboard_set_image(const unsigned char* png, int len);
extern char* gx_screen_list(void* handle);
extern void gx_screen_free(char* ptr);
extern void gx_platform_set_event_cb(void (*cb)(const char*, void*), unsigned long long ctx);
extern int  gx_hotkey_register(const char* accelerator);
extern int  gx_hotkey_unregister(const char* accelerator);
extern void gx_hotkey_clear();
extern int  gx_dialog_message(const char* title, const char* message, int level);
extern int  gx_tray_create(const unsigned char* rgba, int w, int h, const char* title, const char* menu_json);
extern void gx_tray_destroy();
extern int  gx_menu_set_app(const char* menu_json);
extern int  gx_menu_popup(void* handle, const char* menu_json, int x, int y);
extern int  gx_platform_pump();
// ---- 屏幕/窗口捕获（PixPin 类能力的采集地基）----
extern int         gx_capture_screen_count();
extern char*       gx_capture_screen_list();
extern char*       gx_window_list();
extern void        gx_capture_string_free(char* ptr);
extern int         gx_capture_screen_rgba(int screen_index, int x, int y, int w, int h, unsigned char** out, int* out_w, int* out_h);
extern int         gx_capture_window_rgba(unsigned long long window_id, unsigned char** out, int* out_w, int* out_h);
extern void        gx_capture_buffer_free(unsigned char* ptr, int len);
// ---- 取色 / 滤镜 / 几何标注 ----
extern char*       gx_color_at(const unsigned char* rgba, int w, int h, int x, int y, int fmt);
extern int         gx_color_parse(const char* text, int* out_r, int* out_g, int* out_b);
extern int         gx_filter_apply(unsigned char* rgba, int w, int h, int kind, int x, int y, int rw, int rh, float param);
extern int         gx_annotate_draw(unsigned char* rgba, int w, int h, const char* shapes_json);
extern int         gx_annotate_text_draw(unsigned char* rgba, int w, int h, int x, int y, const char* text, float font_size, const char* color, const char* bg);
extern int         gx_annotate_badge_draw(unsigned char* rgba, int w, int h, int cx, int cy, float radius, int num, const char* color, const char* text_color);
extern int         gx_measure_text_advances(const char* family, int size, float* narrow, float* wide);
extern uint64_t    gx_bench_frame(const uint8_t* buf, int len, float width, float height, int iters);
extern uint64_t    gx_bench_frame_cached(const uint8_t* buf, int len, float width, float height, int iters);
// 通信效率实验（bench-only）：隔离帧传输各段成本，mode 见 Rust gx_bench_comm 注释。
extern uint64_t    gx_bench_comm(const uint8_t* buf, int len, int iters, int mode);

// 镜像一致性探针（纯 CPU，不依赖窗口/GPU）。
extern void        gx_mirror_reset();
extern int         gx_mirror_apply(const uint8_t* buf, int len);
extern int         gx_mirror_node_count();
extern int         gx_mirror_dump(char* out, int cap);
extern uint64_t    gx_mirror_counts();

// GPU Offscreen：真实场景树 → 真实 GPU 离屏渲染 → 像素回读。
extern int gx_offscreen_render_scene(const uint8_t* buf, int len, int w, int h, float dpr, uint8_t* out, int cap);
// CPUI CPU Offscreen：声明在 cpui_ffi.go（build tag gox_cpui，主构建不含）。
extern int gx_offscreen_render_inspector(const uint8_t* buf, int len, int w, int h, float dpr, const char* node_id, uint8_t* out, int cap);
extern int gx_offscreen_available();
// GPU Offscreen：全节点布局盒导出（probe 位置断言）。
extern char* gx_offscreen_node_boxes(const uint8_t* buf, int len, int w, int h, float dpr);
extern void gx_offscreen_boxes_free(char* ptr);

// L4 原生输入链路：物理坐标 → Rust 真实命中 → InputEvent wire。
extern char* gx_native_hit(const uint8_t* buf, int len, int w, int h, float dpr, const char* kind, float x, float y, const char* value);
extern void gx_native_event_free(char* ptr);

// 定义在 bridge.c：把 Go 导出回调注册给 Rust。
extern void install_event_cb(void* handle, void* ctx);
extern void install_platform_event_cb(unsigned long long ctx);
extern void install_global_input_event_cb(unsigned long long ctx);
extern int  gx_global_input_start();
extern void gx_global_input_stop();
extern int  gx_global_input_pump();
*/
import "C"

import (
	"encoding/json"
	"runtime/debug"
	"unsafe"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// bridgePanicHook 是 inspector 调试桥注入的 cgo 回调 panic 观察钩子。
// Go panic 穿越 cgo 边界是 fatal（外层 recover 救不了），必须在回调内部
// 就地 recover 并上报。默认 nil，零开销。
var bridgePanicHook func(phase string, r any, stack []byte)

// SetBridgePanicHook 注入/注销 cgo 回调 panic 钩子（调试专用，nil 注销）。
func SetBridgePanicHook(fn func(phase string, r any, stack []byte)) {
	bridgePanicHook = fn
}

//export goEventBridge
func goEventBridge(jsonPtr *C.char, ctx unsafe.Pointer) {
	defer func() {
		if r := recover(); r != nil {
			// cgo 回调内 panic 不能外抛（会 fatal 整个进程），就地吞掉并上报。
			if hook := bridgePanicHook; hook != nil {
				hook("cgo-event", r, debug.Stack())
			}
		}
	}()
	s := C.GoString(jsonPtr)
	var ev inputEvent
	if err := json.Unmarshal([]byte(s), &ev); err != nil {
		return
	}
	// 布局回流事件：不进业务 events 通道，直接发布到 scene 回流总线。
	// 回调会写 signal → requestDraw，经 UIExecutorDispatcher 投递到 UI 线程，
	// 不会在本回调（Rust 事件线程）里重入 Draw。
	if ev.Kind == "measured" {
		publishMeasuredWire(ev.Text)
		return
	}
	windowsMu.Lock()
	w := windows[uintptr(ctx)]
	windowsMu.Unlock()
	if w != nil {
		// 分级投递（评审 P1）：可靠事件不丢、可合并事件保留最新，且全部非阻塞，
		// 绝不卡住 Rust 事件循环线程。
		w.postEvent(ev)
	}
}

// publishMeasuredWire 解析 Rust 的 [[id, w, h], ...] 并发布到 scene 回流总线。
func publishMeasuredWire(text string) {
	var rows [][3]any
	if err := json.Unmarshal([]byte(text), &rows); err != nil {
		return
	}
	ms := make([]scene.Measured, 0, len(rows))
	for _, r := range rows {
		id, ok := r[0].(string)
		if !ok || id == "" {
			continue
		}
		w, wok := r[1].(float64)
		h, hok := r[2].(float64)
		if !wok || !hok {
			continue
		}
		ms = append(ms, scene.Measured{
			ID: scene.ParseNodeID(id),
			W:  w,
			H:  h,
		})
	}
	scene.PublishMeasured(ms)
}

// ---- C 调用的 Go 封装（window.go 只用这些，不直接 import "C"）----

func cWindowNew(width, height int, title string) unsafe.Pointer {
	ct := C.CString(title)
	defer C.free(unsafe.Pointer(ct))
	return C.gx_window_new(C.int(width), C.int(height), ct)
}

// cWindowNewEx 携带外观配置创建窗口。decorated: -1=默认/0=无边框/1=有边框；
// transparent/alwaysOnTop 为 0 或 1；opacity<=0 或 >1 表示不设置；
// visible=false 以隐藏状态创建（预热待命窗口），后续经 cWindowSetVisible 显示。
func cWindowNewEx(width, height int, title string, decorated int, transparent, alwaysOnTop bool, opacity float32, visible bool) unsafe.Pointer {
	ct := C.CString(title)
	defer C.free(unsafe.Pointer(ct))
	return C.gx_window_new_ex(
		C.int(width), C.int(height), ct,
		C.int(decorated),
		cBool(transparent), cBool(alwaysOnTop),
		C.float(opacity), cBool(visible),
	)
}

// cWindowSetVisible 显示/隐藏窗口（不销毁，surface 与事件循环保持存活）。
func cWindowSetVisible(handle unsafe.Pointer, on bool) int {
	return int(C.gx_window_ctl_set_visible(handle, cBool(on)))
}

func cBool(v bool) C.int {
	if v {
		return 1
	}
	return 0
}

func cWindowDraw(handle unsafe.Pointer, buf []byte) int {
	if len(buf) == 0 {
		return 0
	}
	return int(C.gx_window_draw(handle, (*C.uint8_t)(unsafe.Pointer(&buf[0])), C.int(len(buf))))
}

// cWindowTakeFullSync 查询 Rust 侧是否因队列过载背压丢弃了未消费帧（读后清零）。
// 返回 1 表示镜像已失步，Go Host 下一帧必须以 FullSync 全量重建
// （BACKEND_ARCHITECTURE_V2 §六.2）。
func cWindowTakeFullSync(handle unsafe.Pointer) int {
	return int(C.gx_window_take_fullsync(handle))
}

func cWindowSetEventCb(handle unsafe.Pointer, ctx uintptr) {
	C.install_event_cb(handle, unsafe.Pointer(ctx))
}

// cWindowPoll 非阻塞泵一轮 Rust winit 事件。
// 返回 1=继续；0=事件循环已退出（应走关闭流程）；2=参数错/内部 panic。
func cWindowPoll(handle unsafe.Pointer) int {
	return int(C.gx_window_pump(handle))
}

// cWindowSetVSync 切换 Rust 侧 present 模式（VSyncControl，P4.5）。
// 返回 0=成功；1=surface 不支持（保持原值）；2=参数/句柄无效。
func cWindowSetVSync(handle unsafe.Pointer, mode int) int {
	return int(C.gx_window_set_vsync(handle, C.int(mode)))
}

// cWindowSetMousePassthrough 设置鼠标穿透模式（MousePassthrough）。
// mode：0=关 1=整窗级 2=区域级。返回 0=成功；1=空句柄；2=参数非法；
// 3=平台不支持/系统库缺失（Rust 侧已记日志）。
func cWindowSetMousePassthrough(handle unsafe.Pointer, mode int) int {
	return int(C.gx_window_set_mouse_passthrough(handle, C.int(mode)))
}

// cWindowGetVSync 读取当前请求的 vsync 模式码（0/1/2；句柄无效 -1）。
func cWindowGetVSync(handle unsafe.Pointer) int {
	return int(C.gx_window_get_vsync(handle))
}

// cWindowSetIMEAllowed 按焦点开关 IME（P1-3）：仅文本输入节点获焦时 on=true。
// 返回 0=成功；1=空句柄。
func cWindowSetIMEAllowed(handle unsafe.Pointer, on bool) int {
	v := 0
	if on {
		v = 1
	}
	return int(C.gx_window_set_ime_allowed(handle, C.int(v)))
}

// cWindowSetIMECursorArea 下发 IME 候选框锚点（P1-3）：caret 的物理像素矩形。
// 窗口/输入法据此定位候选窗，修复候选窗固定飘在左上角的问题。
// 返回 0=成功；1=空句柄。
func cWindowSetIMECursorArea(handle unsafe.Pointer, x, y, w, h float32) int {
	return int(C.gx_window_set_ime_cursor_area(handle, C.float(x), C.float(y), C.float(w), C.float(h)))
}

// cWindowClose 只请求 Rust 事件循环退出，不释放 handle 内存（评审 P0 生命周期）。
func cWindowClose(handle unsafe.Pointer) {
	C.gx_window_close(handle)
}

// cWindowDestroy 真正释放 Rust Backend（Arc::from_raw）。
// 必须在 cWindowPoll 返回 0（事件循环已退出）之后调用，杜绝 pump/destroy 竞争
// 下的 use-after-free。
func cWindowDestroy(handle unsafe.Pointer) {
	C.gx_window_destroy(handle)
}

func cVersion() string {
	return C.GoString(C.gx_window_version())
}

// cDebugInfo 拉取 E2E 调试导出 JSON（窗口逻辑尺寸 + 最近一帧命中框）。
// handle 必传：Rust 侧按 Backend* 解引用，缺省传垃圾指针会 SIGSEGV。
func cDebugInfo(handle unsafe.Pointer) string {
	ptr := C.gx_window_debug_info(handle)
	defer C.gx_window_debug_free(ptr)
	return C.GoString(ptr)
}

// cPerfInfo 拉取 Inspector 性能采样 JSON（最近 limit 帧耗时/图元数/FPS 汇总）。
// 仅 GX_INSPECT=1 时 Rust 侧采集；未启用返回 enabled:false。
func cPerfInfo(handle unsafe.Pointer, limit uint32) string {
	ptr := C.gx_window_perf_info(handle, C.uint(limit))
	defer C.gx_window_debug_free(ptr)
	return C.GoString(ptr)
}

// cMemInfo 拉取 Inspector 内存采样 JSON（最近 limit 个样本的 RSS / 节点数）。
// 仅 GX_INSPECT=1 时 Rust 侧采集；未启用返回 enabled:false。
func cMemInfo(handle unsafe.Pointer, limit uint32) string {
	ptr := C.gx_window_mem_info(handle, C.uint(limit))
	defer C.gx_window_debug_free(ptr)
	return C.GoString(ptr)
}

// cInspectorSet/cInspectorClear 控制 Rust 渲染层的 inspector 蒙层。
// 返回 0 成功；handle 必须来自已打开的窗口，否则 Rust 侧返回非 0（不 panic）。
func cInspectorSet(handle unsafe.Pointer, nodeID string) int {
	cstr := C.CString(nodeID)
	defer C.free(unsafe.Pointer(cstr))
	return int(C.gx_window_inspector_set(handle, cstr))
}

func cInspectorClear(handle unsafe.Pointer) int {
	return int(C.gx_window_inspector_clear(handle))
}

// cRepaintFlash 控制 Rust 渲染层的重绘闪烁开关（仅 GX_INSPECT=1 有效，其余空操作）。
func cRepaintFlash(handle unsafe.Pointer, on bool) int {
	v := 0
	if on {
		v = 1
	}
	return int(C.gx_window_repaint_flash(handle, C.int(v)))
}

// cNodeProps 读取节点生效属性（原始 props 合并编辑覆盖），JSON 对象原文。
func cNodeProps(handle unsafe.Pointer, nodeID string) string {
	cstr := C.CString(nodeID)
	defer C.free(unsafe.Pointer(cstr))
	ptr := C.gx_window_node_props(handle, cstr)
	defer C.gx_window_debug_free(ptr)
	return C.GoString(ptr)
}

// cVideoState 读取 video 节点实时播放状态 JSON；空串表示无该解码器。
func cVideoState(nodeID string) string {
	cstr := C.CString(nodeID)
	defer C.free(unsafe.Pointer(cstr))
	ptr := C.gx_video_state(cstr)
	if ptr == nil {
		return ""
	}
	defer C.gx_window_debug_free(ptr)
	return C.GoString(ptr)
}

// cAudioState 读取 audio 节点实时播放状态 JSON；空串表示无该播放器。
func cAudioState(nodeID string) string {
	cstr := C.CString(nodeID)
	defer C.free(unsafe.Pointer(cstr))
	ptr := C.gx_audio_state(cstr)
	if ptr == nil {
		return ""
	}
	defer C.gx_window_debug_free(ptr)
	return C.GoString(ptr)
}

// cSetProp / cClearProp / cClearAllProps 写回属性覆盖（返回 0 成功）。
func cSetProp(handle unsafe.Pointer, nodeID, key, value string) int {
	a, b, c := C.CString(nodeID), C.CString(key), C.CString(value)
	defer C.free(unsafe.Pointer(a))
	defer C.free(unsafe.Pointer(b))
	defer C.free(unsafe.Pointer(c))
	return int(C.gx_window_set_prop(handle, a, b, c))
}

func cClearProp(handle unsafe.Pointer, nodeID, key string) int {
	a, b := C.CString(nodeID), C.CString(key)
	defer C.free(unsafe.Pointer(a))
	defer C.free(unsafe.Pointer(b))
	return int(C.gx_window_clear_prop(handle, a, b))
}

func cClearAllProps(handle unsafe.Pointer) int {
	return int(C.gx_window_clear_all_props(handle))
}

// cClipboardGet 读取系统剪贴板（无显示服务/feature 关闭返回空串）。
func cClipboardGet() string {
	ptr := C.gx_clipboard_get()
	defer C.gx_clipboard_free(ptr)
	return C.GoString(ptr)
}

// cClipboardSet 写系统剪贴板。返回是否成功（无显示环境 false，不 panic）。
func cClipboardSet(text string) bool {
	cstr := C.CString(text)
	defer C.free(unsafe.Pointer(cstr))
	return int(C.gx_clipboard_set(cstr)) == 0
}

// cDragSetPayload 写入本次原生拖拽会话的 dataTransfer 载荷（源在 onDragStart 时调用）。
// 后续 dragover/drop 事件会携带它回投到目标的 onDragOver/onDrop handler。
func cDragSetPayload(payload string) {
	cstr := C.CString(payload)
	defer C.free(unsafe.Pointer(cstr))
	C.gx_drag_set_payload(cstr)
}

// cDragGetPayload 读回 backend 当前持有的 dataTransfer 载荷（往返验证用）。
func cDragGetPayload() string {
	ptr := C.gx_drag_get_payload()
	defer C.gx_drag_payload_free(ptr)
	return C.GoString(ptr)
}

// ---------- platform 桌面能力 C ABI 包装 ----------

func cWinSetTitle(h unsafe.Pointer, title string) bool {
	c := C.CString(title)
	defer C.free(unsafe.Pointer(c))
	return C.gx_window_ctl_set_title(h, c) == 0
}
func cWinSetSize(h unsafe.Pointer, w, height int) bool {
	return C.gx_window_ctl_set_size(h, C.int(w), C.int(height)) == 0
}
func cWinSetPosition(h unsafe.Pointer, x, y int) bool {
	return C.gx_window_ctl_set_position(h, C.int(x), C.int(y)) == 0
}
func cWinGetBounds(h unsafe.Pointer) (x, y, w, height int, ok bool) {
	var out [4]C.int
	if C.gx_window_ctl_get_bounds(h, &out[0]) != 0 {
		return 0, 0, 0, 0, false
	}
	return int(out[0]), int(out[1]), int(out[2]), int(out[3]), true
}
func cWinMaximize(h unsafe.Pointer) bool { return C.gx_window_ctl_maximize(h) == 0 }
func cWinMinimize(h unsafe.Pointer) bool { return C.gx_window_ctl_minimize(h) == 0 }
func cWinRestore(h unsafe.Pointer) bool  { return C.gx_window_ctl_restore(h) == 0 }
func cWinFullscreen(h unsafe.Pointer, on bool) bool {
	v := C.int(0)
	if on {
		v = 1
	}
	return C.gx_window_ctl_set_fullscreen(h, v) == 0
}
func cWinCenter(h unsafe.Pointer) bool { return C.gx_window_ctl_center(h) == 0 }

// cClipboardGetImage 返回 PNG 字节。
func cClipboardGetImage() ([]byte, bool) {
	var ptr *C.uchar
	var n C.int
	if C.gx_clipboard_get_image(&ptr, &n) != 0 || ptr == nil || n <= 0 {
		return nil, false
	}
	defer C.gx_clipboard_image_free(ptr, n)
	return C.GoBytes(unsafe.Pointer(ptr), n), true
}
func cClipboardSetImage(png []byte) bool {
	if len(png) == 0 {
		return false
	}
	return C.gx_clipboard_set_image((*C.uchar)(unsafe.Pointer(&png[0])), C.int(len(png))) == 0
}

func cScreenList(h unsafe.Pointer) string {
	ptr := C.gx_screen_list(h)
	defer C.gx_screen_free(ptr)
	return C.GoString(ptr)
}

func cHotkeyRegister(acc string) bool {
	c := C.CString(acc)
	defer C.free(unsafe.Pointer(c))
	return C.gx_hotkey_register(c) == 0
}
func cHotkeyUnregister(acc string) bool {
	c := C.CString(acc)
	defer C.free(unsafe.Pointer(c))
	return C.gx_hotkey_unregister(c) == 0
}
func cHotkeyClear() { C.gx_hotkey_clear() }

func cDialogMessage(title, message string, level int) bool {
	t := C.CString(title)
	m := C.CString(message)
	defer C.free(unsafe.Pointer(t))
	defer C.free(unsafe.Pointer(m))
	return C.gx_dialog_message(t, m, C.int(level)) == 0
}

func cTrayCreate(rgba []byte, w, h int, title, menuJSON string) bool {
	t := C.CString(title)
	j := C.CString(menuJSON)
	defer C.free(unsafe.Pointer(t))
	defer C.free(unsafe.Pointer(j))
	var p *C.uchar
	if len(rgba) > 0 {
		p = (*C.uchar)(unsafe.Pointer(&rgba[0]))
	}
	return C.gx_tray_create(p, C.int(w), C.int(h), t, j) == 0
}
func cTrayDestroy() { C.gx_tray_destroy() }

func cMenuSetApp(menuJSON string) bool {
	j := C.CString(menuJSON)
	defer C.free(unsafe.Pointer(j))
	return C.gx_menu_set_app(j) == 0
}
func cMenuPopup(h unsafe.Pointer, menuJSON string, x, y int) bool {
	j := C.CString(menuJSON)
	defer C.free(unsafe.Pointer(j))
	return C.gx_menu_popup(h, j, C.int(x), C.int(y)) == 0
}

//export goPlatformEventBridge
func goPlatformEventBridge(jsonPtr *C.char, ctx unsafe.Pointer) {
	defer func() {
		if r := recover(); r != nil {
			if hook := bridgePanicHook; hook != nil {
				hook("cgo-platform", r, debug.Stack())
			}
		}
	}()
	dispatchPlatformEvent(C.GoString(jsonPtr))
}

// installPlatformEventCbOnce 把 Go 的平台事件回调注册给 Rust（在 ffi.go 调用 C）。
func installPlatformEventCbOnce() { C.install_platform_event_cb(0) }

//export goGlobalInputBridge
func goGlobalInputBridge(jsonPtr *C.char, ctx unsafe.Pointer) {
	defer func() {
		if r := recover(); r != nil {
			if hook := bridgePanicHook; hook != nil {
				hook("cgo-global-input", r, debug.Stack())
			}
		}
	}()
	dispatchGlobalInputEvent(C.GoString(jsonPtr))
}

func installGlobalInputEventCbOnce() { C.install_global_input_event_cb(0) }

// cMeasureTextAdvances 调 Rust 编辑器字符 advance 实测（gx_measure_text_advances）。
// 返回 narrow（ASCII 样本平均 advance）与 wide（CJK 样本平均 advance）；
// Rust 侧失败（出参空）时返回 0, 0，由上层语义兜底。
func cMeasureTextAdvances(family string, size int) (float64, float64) {
	cFamily := C.CString(family)
	defer C.free(unsafe.Pointer(cFamily))
	var narrow, wide C.float
	rc := C.gx_measure_text_advances(cFamily, C.int(size), &narrow, &wide)
	if rc != 0 {
		return 0, 0
	}
	return float64(narrow), float64(wide)
}

// cBenchFrame 调 Rust 纯 CPU 管线基准，返回 iters 次累计纳秒。
// cBenchFrameCached 调 Rust 缓存命中基准（同一棵树 → 布局复用只跑 emit），
// 与 cBenchFrame 的比值即纯绘制属性变化帧的加速比。
func cBenchFrameCached(buf []byte, width, height float32, iters int) uint64 {
	if len(buf) == 0 {
		return 0
	}
	return uint64(C.gx_bench_frame_cached(
		(*C.uint8_t)(unsafe.Pointer(&buf[0])), C.int(len(buf)),
		C.float(width), C.float(height), C.int(iters)))
}

func cBenchFrame(buf []byte, width, height float32, iters int) uint64 {
	if len(buf) == 0 {
		return 0
	}
	return uint64(C.gx_bench_frame(
		(*C.uint8_t)(unsafe.Pointer(&buf[0])), C.int(len(buf)),
		C.float(width), C.float(height), C.int(iters),
	))
}

// cBenchComm 通信效率实验封装：mode 0=to_vec+parse+build(当前)、
// 1=零拷贝借视图 parse+build(共享内存)、2=纯 memcpy、3=纯 parse。
func cBenchComm(buf []byte, iters, mode int) uint64 {
	if len(buf) == 0 {
		return 0
	}
	return uint64(C.gx_bench_comm(
		(*C.uint8_t)(unsafe.Pointer(&buf[0])), C.int(len(buf)),
		C.int(iters), C.int(mode),
	))
}

// ---- 镜像一致性探针封装（测试用）----

func mirrorReset() { C.gx_mirror_reset() }
func mirrorApply(buf []byte) int {
	if len(buf) == 0 {
		return 2
	}
	return int(C.gx_mirror_apply((*C.uint8_t)(unsafe.Pointer(&buf[0])), C.int(len(buf))))
}
func mirrorNodeCount() int { return int(C.gx_mirror_node_count()) }
func mirrorCounts() (applied, failed uint64) {
	c := uint64(C.gx_mirror_counts())
	return c >> 32, c & 0xFFFFFFFF
}
func mirrorDump() string {
	buf := make([]byte, 1<<20) // 1MB 足够 1000 节点的 id:text 摘要
	n := int(C.gx_mirror_dump((*C.char)(unsafe.Pointer(&buf[0])), C.int(len(buf))))
	if n < 0 {
		return ""
	}
	return string(buf[:n])
}

// offscreenAvailable 探测本构建是否具备 GPU 离屏能力（无需渲染）。
func offscreenAvailable() bool { return C.gx_offscreen_available() != 0 }

// OffscreenAvailable 是 offscreenAvailable 的导出版，供外部工具/验证程序探测 GPU 离屏能力。
func OffscreenAvailable() bool { return offscreenAvailable() }

// offscreenRenderScene 用真实 GPU 离屏渲染场景帧，回读 RGBA8888 像素。
// 返回 (像素, 错误码)；错误码 0=成功，2=无 GPU adapter，其他见 Rust C ABI 注释。
func offscreenRenderScene(frame []byte, w, h int, dpr float32) ([]byte, int) {
	out := make([]byte, w*h*4)
	var op *C.uint8_t
	if len(out) > 0 {
		op = (*C.uint8_t)(unsafe.Pointer(&out[0]))
	}
	var bp *C.uint8_t
	if len(frame) > 0 {
		bp = (*C.uint8_t)(unsafe.Pointer(&frame[0]))
	}
	rc := int(C.gx_offscreen_render_scene(
		bp, C.int(len(frame)), C.int(w), C.int(h), C.float(dpr), op, C.int(len(out)),
	))
	if rc != 0 {
		return nil, rc
	}
	return out, 0
}

// offscreenRenderSceneCPU / OffscreenRenderSceneCPU 移至 cpui_ffi.go
// （build tag gox_cpui）：主构建不引入 CPUI C ABI 引用，否则链接
// 无 CPUI 符号的预编译静态库（rust-prebuilt 默认无 feature cpui）时
// cgo prolog 报 undefined reference。

// OffscreenRenderInspector 用真实 GPU 离屏渲染带 inspector 蒙层的场景帧。
// nodeID 为空则无蒙层（等价于 offscreenRenderScene）；返回 (RGBA8888, 错误码)，
// 错误码 4 表示节点未找到。供 e2e 像素级验证蒙层（暗化环/挖空/描边/标签）。
func OffscreenRenderInspector(frame []byte, w, h int, dpr float32, nodeID string) ([]byte, int) {
	out := make([]byte, w*h*4)
	var op *C.uint8_t
	if len(out) > 0 {
		op = (*C.uint8_t)(unsafe.Pointer(&out[0]))
	}
	var bp *C.uint8_t
	if len(frame) > 0 {
		bp = (*C.uint8_t)(unsafe.Pointer(&frame[0]))
	}
	cstr := C.CString(nodeID)
	defer C.free(unsafe.Pointer(cstr))
	rc := int(C.gx_offscreen_render_inspector(
		bp, C.int(len(frame)), C.int(w), C.int(h), C.float(dpr), cstr, op, C.int(len(out)),
	))
	if rc != 0 {
		return nil, rc
	}
	return out, 0
}

// offscreenNodeBoxes 从真实 GPU 离屏渲染管线导出全节点布局盒。
// 返回 JSON：{"w":..,"h":..,"boxes":[{"id":nid,"x":..,"y":..,"w":..,"h":..}]}。
// 只做场景 prepare（布局 + 指令构建），不重复 GPU draw；无 adapter 返回空串。
// OffscreenNodeBoxExport 是 offscreenNodeBoxes 的导出版，供外部验证程序导出节点布局盒。
func OffscreenNodeBoxExport(frame []byte, w, h int, dpr float32) string { return offscreenNodeBoxes(frame, w, h, dpr) }

func offscreenNodeBoxes(frame []byte, w, h int, dpr float32) string {
	var bp *C.uint8_t
	if len(frame) > 0 {
		bp = (*C.uint8_t)(unsafe.Pointer(&frame[0]))
	}
	ptr := C.gx_offscreen_node_boxes(bp, C.int(len(frame)), C.int(w), C.int(h), C.float(dpr))
	defer C.gx_offscreen_boxes_free(ptr)
	if ptr == nil {
		return ""
	}
	return C.GoString(ptr)
}

// nativeHit 走 Rust 真实命中测试把物理坐标翻译成 InputEvent wire（L4 原生输入链路）。
// 与生产窗口输入处理复用同一命中规则（浮层优先 / 最小面积 / 裁剪检查）。
// kind: "click" | "input"；返回 InputEvent JSON，未命中 / 无 adapter 返回空串。
func nativeHit(frame []byte, w, h int, dpr float32, kind string, x, y float32, value string) string {
	var bp *C.uint8_t
	if len(frame) > 0 {
		bp = (*C.uint8_t)(unsafe.Pointer(&frame[0]))
	}
	ckind := C.CString(kind)
	defer C.free(unsafe.Pointer(ckind))
	cval := C.CString(value)
	defer C.free(unsafe.Pointer(cval))
	ptr := C.gx_native_hit(bp, C.int(len(frame)), C.int(w), C.int(h), C.float(dpr),
		ckind, C.float(x), C.float(y), cval)
	defer C.gx_native_event_free(ptr)
	if ptr == nil {
		return ""
	}
	return C.GoString(ptr)
}
