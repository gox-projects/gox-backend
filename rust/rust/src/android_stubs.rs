//! Android target 的桌面 ABI stub：backend/rust/go 包的 ffi.go 声明了完整
//! 桌面 ABI 面（gx_window_* / gx_clipboard_*），android 交叉编译时这些 winit
//! 符号不编译（宿主是 Go x/mobile NativeActivity，渲染走 android_abi.rs）。
//! 为让 Go 侧包在 android target 也能编译链接（复用其序列化器），这里提供
//! 同签名空实现：任何调用都返回失败并打日志——生产路径绝不调用。

use std::ffi::{c_char, c_int, c_uchar, c_uint, c_void};

macro_rules! stub_warn {
    ($name:literal) => {
        eprintln!(concat!("[gx-android] ", $name, " 是桌面 ABI，Android 端不可用（请走 gx_android_*）"));
    };
}

#[no_mangle]
pub extern "C" fn gx_window_new(
    _width: c_int,
    _height: c_int,
    _title: *const c_char,
) -> *mut c_void {
    stub_warn!("gx_window_new");
    std::ptr::null_mut()
}

#[no_mangle]
pub extern "C" fn gx_window_new_ex(
    _width: c_int,
    _height: c_int,
    _title: *const c_char,
    _decorated: c_int,
    _transparent: c_int,
    _always_on_top: c_int,
    _opacity: f32,
    _visible: c_int,
) -> *mut c_void {
    stub_warn!("gx_window_new_ex");
    std::ptr::null_mut()
}

#[no_mangle]
pub extern "C" fn gx_window_pump(_handle: *mut c_void) -> c_int {
    stub_warn!("gx_window_pump");
    1
}

#[no_mangle]
pub extern "C" fn gx_window_close(_handle: *mut c_void) {
    stub_warn!("gx_window_close");
}

#[no_mangle]
pub extern "C" fn gx_window_destroy(_handle: *mut c_void) {
    stub_warn!("gx_window_destroy");
}

#[no_mangle]
pub extern "C" fn gx_window_set_vsync(_handle: *mut c_void, _mode: c_int) -> c_int {
    -1
}

#[no_mangle]
pub extern "C" fn gx_window_get_vsync(_handle: *mut c_void) -> c_int {
    -1
}

#[no_mangle]
pub extern "C" fn gx_window_debug_info() -> *mut c_char {
    stub_warn!("gx_window_debug_info");
    b"android: use gx_android_* ABI\0".as_ptr() as *mut c_char
}

#[no_mangle]
pub unsafe extern "C" fn gx_window_debug_free(_ptr: *mut c_char) {}

#[no_mangle]
pub extern "C" fn gx_clipboard_get() -> *mut c_char {
    std::ptr::null_mut()
}

#[no_mangle]
pub unsafe extern "C" fn gx_clipboard_free(_ptr: *mut c_char) {}

#[no_mangle]
pub extern "C" fn gx_clipboard_set(_text: *const c_char) -> c_int {
    -1
}

/// MousePassthrough 为桌面能力：Android 返回 2（平台不支持）。
#[no_mangle]
pub extern "C" fn gx_window_set_mouse_passthrough(_handle: *mut c_void, _mode: i32) -> i32 {
    2
}

// ---------------------------------------------------------------------------
// 桌面平台能力（窗口控制/剪贴板图片/屏幕/托盘/菜单/热键/对话框/Inspector/IME）
// 在 Android 上均不可用。ffi.go 声明了完整桌面 ABI 面，Go 侧包在 android
// target 也会编译进来，因此这里补齐同签名空实现，避免 dlopen 时找不到符号。
// 生产路径（gx_android_* ABI）绝不调用这些函数。
// ---------------------------------------------------------------------------

// ---- 窗口控制 ----
#[no_mangle]
pub extern "C" fn gx_window_ctl_set_title(_h: *mut c_void, _t: *const c_char) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_set_size(_h: *mut c_void, _w: c_int, _ht: c_int) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_set_position(_h: *mut c_void, _x: c_int, _y: c_int) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_get_bounds(_h: *mut c_void, _out: *mut c_int) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_maximize(_h: *mut c_void) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_minimize(_h: *mut c_void) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_restore(_h: *mut c_void) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_set_fullscreen(_h: *mut c_void, _on: c_int) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_ctl_center(_h: *mut c_void) -> c_int { -1 }

// ---- IME（桌面窗口级；Android 走系统 InputConnection）----
#[no_mangle]
pub extern "C" fn gx_window_set_ime_allowed(_h: *mut c_void, _on: c_int) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_set_ime_cursor_area(
    _h: *mut c_void, _x: f32, _y: f32, _w: f32, _ht: f32,
) -> c_int { -1 }

// ---- 剪贴板图片（PNG）----
#[no_mangle]
pub unsafe extern "C" fn gx_clipboard_get_image(_out: *mut *mut c_uchar, _out_len: *mut c_int) -> c_int { -1 }
#[no_mangle]
pub unsafe extern "C" fn gx_clipboard_image_free(_ptr: *mut c_uchar, _len: c_int) {}
#[no_mangle]
pub unsafe extern "C" fn gx_clipboard_set_image(_png: *const c_uchar, _len: c_int) -> c_int { -1 }

// ---- 屏幕枚举 ----
#[no_mangle]
pub extern "C" fn gx_screen_list(_h: *mut c_void) -> *mut c_char { std::ptr::null_mut() }
#[no_mangle]
pub unsafe extern "C" fn gx_screen_free(_ptr: *mut c_char) {}

// ---- 平台事件回调 ----
#[no_mangle]
pub extern "C" fn gx_platform_set_event_cb(
    _cb: Option<unsafe extern "C" fn(*const c_char, *mut c_void)>, _ctx: u64,
) {}

// ---- 全局热键 ----
#[no_mangle]
pub extern "C" fn gx_hotkey_register(_accel: *const c_char) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_hotkey_unregister(_accel: *const c_char) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_hotkey_clear() {}

// ---- 原生对话框 ----
#[no_mangle]
pub extern "C" fn gx_dialog_message(
    _title: *const c_char, _msg: *const c_char, _level: c_int,
) -> c_int { -1 }

// ---- 托盘 / 菜单 ----
#[no_mangle]
pub unsafe extern "C" fn gx_tray_create(
    _rgba: *const c_uchar, _w: c_int, _h: c_int, _title: *const c_char, _menu: *const c_char,
) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_tray_destroy() {}
#[no_mangle]
pub extern "C" fn gx_menu_set_app(_menu: *const c_char) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_menu_popup(
    _h: *mut c_void, _menu: *const c_char, _x: c_int, _y: c_int,
) -> c_int { -1 }

// ---- Inspector（桌面窗口级调试）----
#[no_mangle]
pub extern "C" fn gx_video_state(_node_id: *const c_char) -> *mut c_char { std::ptr::null_mut() }
#[no_mangle]
pub extern "C" fn gx_window_perf_info(_h: *mut c_void, _limit: c_uint) -> *mut c_char { std::ptr::null_mut() }
#[no_mangle]
pub extern "C" fn gx_window_mem_info(_h: *mut c_void, _limit: c_uint) -> *mut c_char { std::ptr::null_mut() }
#[no_mangle]
pub extern "C" fn gx_window_inspector_set(_h: *mut c_void, _node_id: *const c_char) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_inspector_clear(_h: *mut c_void) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_repaint_flash(_h: *mut c_void, _on: c_int) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_node_props(_h: *mut c_void, _node_id: *const c_char) -> *mut c_char { std::ptr::null_mut() }
#[no_mangle]
pub extern "C" fn gx_window_set_prop(
    _h: *mut c_void, _node_id: *const c_char, _key: *const c_char, _value: *const c_char,
) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_clear_prop(_h: *mut c_void, _node_id: *const c_char, _key: *const c_char) -> c_int { -1 }
#[no_mangle]
pub extern "C" fn gx_window_clear_all_props(_h: *mut c_void) -> c_int { -1 }
