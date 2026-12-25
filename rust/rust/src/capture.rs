//! 屏幕/窗口捕获与系统窗口枚举 —— PixPin 类能力的采集地基。
//!
//! 与 gx_offscreen_render_scene 的区别：那个是把【自己渲染的 DisplayList】
//! 离屏画成 RGBA；本模块抓的是【操作系统桌面上已有的像素】，供框选截图、
//! 贴图、取色、标注、长截图、录屏使用。
//!
//! C ABI（全部经 ffi_guard! 兜底 panic，堆缓冲配 *_free 释放）：
//!   gx_capture_screen_count() -> c_int
//!   gx_capture_screen_list() -> *mut c_char   JSON 屏幕数组（不依赖窗口句柄）
//!   gx_window_list()         -> *mut c_char   JSON 顶层窗口数组
//!   gx_capture_string_free(ptr)
//!   gx_capture_screen_rgba(screen_index, x, y, w, h, out, out_w, out_h) -> c_int
//!   gx_capture_window_rgba(window_id, out, out_w, out_h) -> c_int
//!   gx_capture_buffer_free(ptr, len)
//!
//! 坐标约定：x/y/w/h 为虚拟桌面【物理像素】坐标（跨多屏统一坐标系）；
//!           w<=0 或 h<=0 表示按 screen_index 抓该屏完整区域。
//! 返回缓冲：RGBA8、自顶向下、stride = width*4，长度 = width*height*4。
//! window_id 为各平台原生句柄：Win32 HWND / macOS CGWindowID / X11 Window。

use std::ffi::{c_char, c_int, CString};

#[cfg(target_os = "linux")]
mod imp;
#[cfg(target_os = "windows")]
mod imp_win;
#[cfg(target_os = "macos")]
mod imp_mac;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod imp_stub;

#[cfg(target_os = "linux")]
use imp as backend;
#[cfg(target_os = "windows")]
use imp_win as backend;
#[cfg(target_os = "macos")]
use imp_mac as backend;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
use imp_stub as backend;

/// 单帧 RGBA8 像素缓冲（自顶向下）。
pub(crate) struct CaptureFrame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// 显示器信息（物理像素）。
pub(crate) struct ScreenInfo {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub scale_factor: f64,
    pub primary: bool,
}

impl ScreenInfo {
    fn to_json(&self, index: usize) -> serde_json::Value {
        serde_json::json!({
            "id": index.to_string(),
            "name": self.name,
            "bounds": { "x": self.x, "y": self.y, "width": self.width, "height": self.height },
            "scaleFactor": self.scale_factor,
            "primary": self.primary,
        })
    }
}

/// 系统顶层窗口信息（用于智能截图 / 元素吸附 / 窗口贴图）。
pub(crate) struct WindowInfo {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub title: String,
    pub pid: u32,
    pub process: String,
}

impl WindowInfo {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id.to_string(),
            "x": self.x,
            "y": self.y,
            "width": self.width,
            "height": self.height,
            "title": self.title,
            "pid": self.pid,
            "process": self.process,
        })
    }
}

fn to_cstring(s: String) -> *mut c_char {
    let bytes = s.into_bytes();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    CString::new(&bytes[..end]).unwrap_or_default().into_raw()
}

/// 释放 gx_capture_screen_list / gx_window_list 返回的堆字符串。
#[no_mangle]
pub unsafe extern "C" fn gx_capture_string_free(ptr: *mut c_char) {
    crate::ffi_guard!({
        if !ptr.is_null() {
            drop(CString::from_raw(ptr));
        }
    })
}

/// 释放 gx_capture_screen_rgba / gx_capture_window_rgba 返回的 RGBA 缓冲。
#[no_mangle]
pub unsafe extern "C" fn gx_capture_buffer_free(ptr: *mut u8, len: c_int) {
    crate::ffi_guard!({
        if !ptr.is_null() && len > 0 {
            drop(Box::from_raw(std::slice::from_raw_parts_mut(ptr, len as usize)));
        }
    })
}

/// 可用显示器数量（失败/无显示器返回 0）。
#[no_mangle]
pub extern "C" fn gx_capture_screen_count() -> c_int {
    crate::ffi_guard!(0, { backend::screens().len() as c_int })
}

/// 显示器列表 JSON（不依赖任何 GX 窗口句柄，应用启动时即可查询）。
#[no_mangle]
pub extern "C" fn gx_capture_screen_list() -> *mut c_char {
    crate::ffi_guard!(std::ptr::null_mut(), {
        let arr: Vec<serde_json::Value> = backend::screens()
            .iter()
            .enumerate()
            .map(|(i, s)| s.to_json(i))
            .collect();
        to_cstring(serde_json::Value::Array(arr).to_string())
    })
}

/// 系统顶层窗口列表 JSON（含可见窗口矩形、标题、进程名）。
#[no_mangle]
pub extern "C" fn gx_window_list() -> *mut c_char {
    crate::ffi_guard!(std::ptr::null_mut(), {
        let arr: Vec<serde_json::Value> = backend::windows()
            .iter()
            .map(|w| w.to_json())
            .collect();
        to_cstring(serde_json::Value::Array(arr).to_string())
    })
}

/// 把一帧写入 C ABI 输出参数；返回 0 成功，-1 失败。
fn emit_frame(
    frame: Option<CaptureFrame>,
    out: *mut *mut u8,
    out_w: *mut c_int,
    out_h: *mut c_int,
) -> c_int {
    let frame = match frame {
        Some(f) if f.width > 0 && f.height > 0 && f.rgba.len() == f.width * f.height * 4 => f,
        _ => return -1,
    };
    if out.is_null() || out_w.is_null() || out_h.is_null() {
        return -1;
    }
    let boxed = frame.rgba.into_boxed_slice();
    let len = boxed.len() as c_int;
    let ptr = Box::into_raw(boxed) as *mut u8;
    unsafe {
        *out = ptr;
        *out_w = frame.width as c_int;
        *out_h = frame.height as c_int;
    }
    0
}

/// 抓取屏幕区域（虚拟桌面物理坐标）；w<=0 或 h<=0 时抓 screen_index 指定屏幕全屏。
#[no_mangle]
pub extern "C" fn gx_capture_screen_rgba(
    screen_index: c_int,
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
    out: *mut *mut u8,
    out_w: *mut c_int,
    out_h: *mut c_int,
) -> c_int {
    crate::ffi_guard!(-1, {
        let (x, y, w, h) = if w <= 0 || h <= 0 {
            let screens = backend::screens();
            if screens.is_empty() {
                return -1;
            }
            let idx = if screen_index < 0 {
                0
            } else {
                (screen_index as usize).min(screens.len() - 1)
            };
            let s = &screens[idx];
            (s.x, s.y, s.width, s.height)
        } else {
            (x, y, w, h)
        };
        emit_frame(backend::capture_rect(x, y, w, h), out, out_w, out_h)
    })
}

/// 抓取指定窗口完整内容（window_id 来自 gx_window_list）。
#[no_mangle]
pub extern "C" fn gx_capture_window_rgba(
    window_id: u64,
    out: *mut *mut u8,
    out_w: *mut c_int,
    out_h: *mut c_int,
) -> c_int {
    crate::ffi_guard!(-1, {
        emit_frame(backend::capture_window(window_id), out, out_w, out_h)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_info_json_shape() {
        let s = ScreenInfo {
            name: "Display-1".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 2.0,
            primary: true,
        };
        let v = s.to_json(0);
        assert_eq!(v["id"], "0");
        assert_eq!(v["bounds"]["width"], 1920);
        assert_eq!(v["scaleFactor"], 2.0);
        assert_eq!(v["primary"], true);
    }

    #[test]
    fn window_info_json_shape() {
        let w = WindowInfo {
            id: 0x1234,
            x: 10,
            y: 20,
            width: 800,
            height: 600,
            title: "Test".into(),
            pid: 42,
            process: "test.exe".into(),
        };
        let v = w.to_json();
        assert_eq!(v["id"], "4660");
        assert_eq!(v["title"], "Test");
        assert_eq!(v["process"], "test.exe");
    }

    #[test]
    fn capture_screen_list_is_valid_json() {
        let p = gx_capture_screen_list();
        assert!(!p.is_null());
        let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_str().unwrap().to_string();
        unsafe { gx_capture_string_free(p) };
        let arr: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert!(arr.is_array());
        let _ = gx_capture_screen_count();
    }

    #[test]
    fn capture_window_list_is_valid_json() {
        let p = gx_window_list();
        assert!(!p.is_null());
        let s = unsafe { std::ffi::CStr::from_ptr(p) }.to_str().unwrap().to_string();
        unsafe { gx_capture_string_free(p) };
        let arr: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert!(arr.is_array());
    }

    #[test]
    fn emit_frame_rejects_bad_input() {
        let mut out: *mut u8 = std::ptr::null_mut();
        let mut w: c_int = 0;
        let mut h: c_int = 0;
        assert_eq!(emit_frame(None, &mut out, &mut w, &mut h), -1);
        assert!(out.is_null());
        let good = CaptureFrame { width: 1, height: 1, rgba: vec![255, 0, 0, 255] };
        assert_eq!(emit_frame(Some(good), &mut out, &mut w, &mut h), 0);
        assert_eq!((w, h), (1, 1));
        assert_eq!(unsafe { std::slice::from_raw_parts(out, 4) }, &[255, 0, 0, 255]);
        unsafe { gx_capture_buffer_free(out, 4) };
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_x11_capture_roundtrip() {
        // 在有 DISPLAY 的环境（含 Xvfb）真实抓屏：验证 RGBA 尺寸与像素可读。
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        let screens = backend::screens();
        if screens.is_empty() {
            return;
        }
        let s = &screens[0];
        let frame = backend::capture_rect(s.x, s.y, s.width.min(64), s.height.min(64))
            .expect("X11 抓屏应成功");
        assert_eq!(frame.rgba.len(), frame.width * frame.height * 4);
        assert!(frame.width > 0 && frame.height > 0);
    }
}
