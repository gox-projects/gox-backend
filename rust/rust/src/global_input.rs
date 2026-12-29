//! 全局鼠标/键盘输入流 —— PixPin 的框选、取色放大镜、Win+拖动贴图、动作录制地基。
//!
//! 与 gx_hotkey_register 的区别：热键只收组合键；本模块提供带时间戳的全局
//! 鼠标移动/按键/滚轮与键盘按下/抬起的完整事件流。
//!
//! C ABI：
//!   gx_global_input_set_event_cb(cb, ctx)  注册回调（JSON 行，同 gx_platform_set_event_cb）
//!   gx_global_input_start() -> c_int       启动全局捕获，0 成功
//!   gx_global_input_stop()                 停止捕获
//!   gx_global_input_pump() -> c_int        非阻塞泵一轮事件（宿主主循环调用）
//!
//! 事件 JSON：
//!   {"type":"mouse_move","x":100,"y":200,"time":...}
//!   {"type":"mouse_down"|"mouse_up","x":..,"y":..,"button":0,"time":..}
//!   {"type":"wheel","x":..,"y":..,"delta":120,"time":..}
//!   {"type":"key_down"|"key_up","code":30,"key":"a","time":..}
//!
//! 平台实现：Linux XRecord（Xtst）、Windows WH_MOUSE_LL/WH_KEYBOARD_LL、
//! macOS CGEventTap。回调在 pump() 的调用线程派发，平台监听线程只做入队。

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock};

#[cfg(target_os = "linux")]
mod imp_linux;
#[cfg(target_os = "windows")]
mod imp_win;
#[cfg(target_os = "macos")]
mod imp_mac;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
mod imp_stub;

#[cfg(target_os = "linux")]
use imp_linux as backend;
#[cfg(target_os = "windows")]
use imp_win as backend;
#[cfg(target_os = "macos")]
use imp_mac as backend;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
use imp_stub as backend;

pub type GlobalInputCb = unsafe extern "C" fn(*const c_char, *mut c_void);

static CB: OnceLock<Mutex<Option<(GlobalInputCb, usize)>>> = OnceLock::new();
static QUEUE: OnceLock<Mutex<Option<VecDeque<String>>>> = OnceLock::new();

fn cb_slot() -> &'static Mutex<Option<(GlobalInputCb, usize)>> {
    CB.get_or_init(|| Mutex::new(None))
}

fn queue() -> &'static Mutex<Option<VecDeque<String>>> {
    QUEUE.get_or_init(|| Mutex::new(Some(VecDeque::new())))
}

/// 平台监听层调用：把一条 JSON 事件入队（有界，防止宿主不 pump 时无限增长）。
pub(crate) fn enqueue(json: String) {
    if let Ok(mut q) = queue().lock() {
        if let Some(q) = q.as_mut() {
            if q.len() >= 4096 {
                q.pop_front();
            }
            q.push_back(json);
        }
    }
}

pub(crate) fn millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn gx_global_input_set_event_cb(cb: Option<GlobalInputCb>, ctx: usize) {
    crate::ffi_guard!({
        if let Ok(mut slot) = cb_slot().lock() {
            *slot = cb.map(|f| (f, ctx));
        }
    })
}

#[no_mangle]
pub extern "C" fn gx_global_input_start() -> c_int {
    crate::ffi_guard!(-1, {
        if let Ok(mut q) = queue().lock() {
            *q = Some(VecDeque::new());
        }
        if backend::start() { 0 } else { -1 }
    })
}

#[no_mangle]
pub extern "C" fn gx_global_input_stop() {
    crate::ffi_guard!({
        backend::stop();
        if let Ok(mut q) = queue().lock() {
            *q = Some(VecDeque::new());
        }
    })
}

/// 限时键位监视（Windows）：宿主在功能活跃期（录制空格暂停、长截图
/// Enter/Escape、框选取消、键鼠可视化）设置要监视的 VK 列表，pump 轮询
/// 其按下/抬起并派发 key 事件；n=0 清空。替代常驻 WH_KEYBOARD_LL 键盘钩子
/// （键录特征，杀软银狐家族误报来源）。
#[no_mangle]
pub extern "C" fn gx_global_input_watch_keys(keys: *const c_int, n: c_int) {
    crate::ffi_guard!({
        if n <= 0 || keys.is_null() {
            backend::watch_set(&[]);
        } else {
            let slice = unsafe { std::slice::from_raw_parts(keys, n as usize) };
            backend::watch_set(slice);
        }
    })
}

/// 限时鼠标监视：宿主在功能活跃期（取色、工具条拖动、取色 overlay、键鼠
/// 可视化）开启，pump 才安装 WH_MOUSE_LL、关闭即卸载——进程常态零 LL 钩子。
#[no_mangle]
pub extern "C" fn gx_global_input_mouse_watch(on: c_int) {
    crate::ffi_guard!({
        backend::mouse_watch(on != 0);
    })
}

/// 非阻塞泵一轮：先让平台层收取本机事件，再派发队列中的 JSON 到回调。
#[no_mangle]
pub extern "C" fn gx_global_input_pump() -> c_int {
    crate::ffi_guard!(0, {
        backend::pump();
        let cb = cb_slot().lock().ok().and_then(|s| *s);
        let mut drained: Vec<String> = Vec::new();
        if let Ok(mut q) = queue().lock() {
            if let Some(q) = q.as_mut() {
                while let Some(e) = q.pop_front() {
                    drained.push(e);
                }
            }
        }
        if let Some((cb, ctx)) = cb {
            for json in drained {
                if let Ok(cs) = std::ffi::CString::new(json) {
                    unsafe { cb(cs.as_ptr(), ctx as *mut c_void) };
                }
            }
        }
        0
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    extern "C" fn capture_cb(s: *const c_char, ctx: *mut c_void) {
        let out = unsafe { &mut *(ctx as *mut Vec<String>) };
        out.push(unsafe { CStr::from_ptr(s) }.to_str().unwrap().to_string());
    }

    #[test]
    fn enqueue_and_pump_delivers_json() {
        let mut got: Vec<String> = Vec::new();
        gx_global_input_set_event_cb(Some(capture_cb), &mut got as *mut _ as usize);
        enqueue(r#"{"type":"mouse_move","x":10,"y":20,"time":1}"#.to_string());
        enqueue(r#"{"type":"key_down","code":30,"key":"a","time":2}"#.to_string());
        assert_eq!(gx_global_input_pump(), 0);
        assert_eq!(got.len(), 2);
        assert!(got[0].contains("mouse_move"));
        assert!(got[1].contains("key_down"));
        gx_global_input_set_event_cb(None, 0);
    }
}
