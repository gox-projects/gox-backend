#include <stddef.h>

/* Rust 侧事件回调类型 */
typedef void (*gx_event_cb)(const char* json, void* ctx);

/* Go 的 //export goEventBridge 生成符号（cgo 生成签名为 char*） */
extern void goEventBridge(char* json, void* ctx);

/* Rust 的注册函数 */
extern void gx_window_set_event_cb(void* handle, gx_event_cb cb, void* ctx);

/*
 * C 跳板：由 Go 调用，把导出的 Go 函数指针注册给 Rust。
 * 放在独立 .c 文件，避免 //export 文件 preamble 不能含函数定义的限制。
 */
void install_event_cb(void* handle, void* ctx) {
    gx_window_set_event_cb(handle, (gx_event_cb)goEventBridge, ctx);
}

/* ---- 平台事件回调（快捷键 / 托盘 / 菜单）---- */
typedef void (*gx_platform_event_cb)(const char* json, void* ctx);
extern void goPlatformEventBridge(char* json, void* ctx);
extern void gx_platform_set_event_cb(gx_platform_event_cb cb, unsigned long long ctx);

void install_platform_event_cb(unsigned long long ctx) {
    gx_platform_set_event_cb((gx_platform_event_cb)goPlatformEventBridge, ctx);
}

/* ---- 全局鼠标/键盘输入流（框选 / 取色放大镜 / Win+拖动贴图）---- */
typedef void (*gx_global_input_cb)(const char* json, void* ctx);
extern void goGlobalInputBridge(char* json, void* ctx);
extern void gx_global_input_set_event_cb(gx_global_input_cb cb, unsigned long long ctx);

void install_global_input_event_cb(unsigned long long ctx) {
    gx_global_input_set_event_cb((gx_global_input_cb)goGlobalInputBridge, ctx);
}
