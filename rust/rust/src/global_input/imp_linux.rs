//! Linux X11 XRecord 全局输入捕获（libXtst）。
//!
//! 使用 XRecordEnableContextAsync + XRecordProcessReplies，由宿主 pump 驱动，
//! 无后台线程、无 XInitThreads 依赖，与现有 gx_platform_pump 轮询模型一致。

use std::ffi::{c_char, c_int, c_uint, c_uchar, c_ulong, c_void, CStr};
use std::sync::Mutex;

use x11::xlib::*;
use x11::xrecord::*;

use super::enqueue;

#[link(name = "Xtst")]
extern "C" {}

static STATE: Mutex<Option<State>> = Mutex::new(None);

struct State {
    ctrl: *mut Display,
    data: *mut Display,
    ctx: c_ulong,
    range: *mut XRecordRange,
}

unsafe impl Send for State {}

const X_RECORD_FROM_SERVER: c_int = 0; // X11/extensions/recordconst.h
const KEY_PRESS: c_int = 2;
const KEY_RELEASE: c_int = 3;
const BUTTON_PRESS: c_int = 4;
const BUTTON_RELEASE: c_int = 5;
const MOTION_NOTIFY: c_int = 6;
const BUTTON4: c_uint = 4;
const BUTTON5: c_uint = 5;

fn key_name(d: *mut Display, keycode: c_uint) -> String {
    if d.is_null() || keycode == 0 {
        return String::new();
    }
    let sym = unsafe { XKeycodeToKeysym(d, keycode as u8, 0) };
    if sym == 0 {
        return String::new();
    }
    let p = unsafe { XKeysymToString(sym) };
    if p.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// XRecord device event 的 8 字节压缩格式（见 Record Extension Protocol Spec）：
///   [0]=type, [1]=detail(keycode/button), [2..4]=sequence, [4..8]=server time
/// 不含指针坐标，需经 XQueryPointer 补充当前根窗口坐标。
fn query_pointer(d: *mut Display) -> (i32, i32) {
    if d.is_null() {
        return (0, 0);
    }
    let root = unsafe { XDefaultRootWindow(d) };
    let mut root_ret = 0;
    let mut child_ret = 0;
    let mut rx = 0;
    let mut ry = 0;
    let mut wx = 0;
    let mut wy = 0;
    let mut mask = 0u32;
    if unsafe { XQueryPointer(d, root, &mut root_ret, &mut child_ret, &mut rx, &mut ry, &mut wx, &mut wy, &mut mask) } != 0 {
        (rx, ry)
    } else {
        (0, 0)
    }
}

unsafe extern "C" fn record_cb(_data: *mut c_char, rec: *mut XRecordInterceptData) {
    if rec.is_null() {
        return;
    }
    let r = &*rec;
    if r.category == X_RECORD_FROM_SERVER && !r.data.is_null() && (r.data_len as usize) >= 8 {
        let raw = std::slice::from_raw_parts(r.data, 8);
        let ty = raw[0] as c_int;
        let detail = raw[1] as c_uint;
        let ctrl = STATE.lock().ok().and_then(|s| s.as_ref().map(|s| s.ctrl)).unwrap_or(std::ptr::null_mut());
        let now = super::millis();
        let json = match ty {
            MOTION_NOTIFY => {
                let (x, y) = query_pointer(ctrl);
                Some(format!(r#"{{"type":"mouse_move","x":{},"y":{},"time":{}}}"#, x, y, now))
            }
            BUTTON_PRESS | BUTTON_RELEASE => {
                let (x, y) = query_pointer(ctrl);
                let kind = if ty == BUTTON_PRESS { "mouse_down" } else { "mouse_up" };
                if detail == BUTTON4 || detail == BUTTON5 {
                    let delta = if detail == BUTTON4 { 120 } else { -120 };
                    Some(format!(r#"{{"type":"wheel","x":{},"y":{},"delta":{},"time":{}}}"#, x, y, delta, now))
                } else {
                    let btn = detail.saturating_sub(1) as i32; // 1→0 左键, 2→1 中键, 3→2 右键
                    Some(format!(r#"{{"type":"{}","x":{},"y":{},"button":{},"time":{}}}"#, kind, x, y, btn, now))
                }
            }
            KEY_PRESS | KEY_RELEASE => {
                let kind = if ty == KEY_PRESS { "key_down" } else { "key_up" };
                let name = key_name(ctrl, detail);
                Some(format!(r#"{{"type":"{}","code":{},"key":"{}","time":{}}}"#, kind, detail, name.replace('"', ""), now))
            }
            _ => None,
        };
        if let Some(json) = json {
            enqueue(json);
        }
    }
    XRecordFreeData(rec);
}

pub(crate) fn start() -> bool {
    let mut slot = match STATE.lock() {
        Ok(s) => s,
        Err(_) => return false,
    };
    if slot.is_some() {
        return true;
    }
    let ctrl = unsafe { XOpenDisplay(std::ptr::null()) };
    let data = unsafe { XOpenDisplay(std::ptr::null()) };
    if ctrl.is_null() || data.is_null() {
        if !ctrl.is_null() { unsafe { XCloseDisplay(ctrl) }; }
        if !data.is_null() { unsafe { XCloseDisplay(data) }; }
        return false;
    }
    unsafe {
        let range = XRecordAllocRange();
        if range.is_null() {
            XCloseDisplay(ctrl);
            XCloseDisplay(data);
            return false;
        }
        // XRecord 规范：first==0 && last==0 表示不录制该类协议；first>last 是错误。
        let empty = XRecordRange8 { first: 0, last: 0 };
        (*range).core_requests = empty;
        (*range).core_replies = empty;
        let ext_empty = XRecordExtRange {
            ext_major: empty,
            ext_minor: XRecordRange16 { first: 0, last: 0 },
        };
        (*range).ext_requests = ext_empty;
        (*range).ext_replies = (*range).ext_requests;
        (*range).delivered_events = empty;
        (*range).device_events = XRecordRange8 { first: KEY_PRESS as u8, last: MOTION_NOTIFY as u8 };
        (*range).errors = empty;
        (*range).client_started = 0;
        (*range).client_died = 0;

        let mut clients: c_ulong = 3; // XRecordAllClients（recordconst.h: Current=1, Future=2, All=3）
        let mut ranges = [range];
        let ctx = XRecordCreateContext(ctrl, 0, &mut clients, 1, ranges.as_mut_ptr(), 1);
        if ctx == 0 {
            XFree(range as *mut c_void);
            XCloseDisplay(ctrl);
            XCloseDisplay(data);
            return false;
        }
        // 必须先同步控制连接，确保服务器已建立 context，否则另一条连接上
        // XRecordEnableContextAsync 会报 XRecordBadContext。
        XSync(ctrl, 0);
        if XRecordEnableContextAsync(data, ctx, Some(record_cb), std::ptr::null_mut()) == 0 {
            XRecordDisableContext(ctrl, ctx);
            XRecordFreeContext(ctrl, ctx);
            XFree(range as *mut c_void);
            XCloseDisplay(ctrl);
            XCloseDisplay(data);
            return false;
        }
        XFlush(data);
        XFlush(ctrl);
        *slot = Some(State { ctrl, data, ctx, range });
    }
    true
}

pub(crate) fn stop() {
    let mut slot = match STATE.lock() {
        Ok(s) => s,
        Err(_) => return,
    };
    if let Some(st) = slot.take() {
        unsafe {
            XRecordDisableContext(st.ctrl, st.ctx);
            XFlush(st.ctrl);
            XRecordFreeContext(st.ctrl, st.ctx);
            XCloseDisplay(st.data);
            XCloseDisplay(st.ctrl);
            XFree(st.range as *mut c_void);
        }
    }
}

pub(crate) fn pump() {
    let data = match STATE.lock() {
        Ok(s) => s.as_ref().map(|s| s.data),
        Err(_) => None,
    };
    if let Some(d) = data {
        unsafe {
            XRecordProcessReplies(d);
            XFlush(d);
        }
    }
}

/// 限时键位监视：非 Windows 平台无此机制（空实现，热键/平台钩子照旧）。
pub(crate) fn watch_set(_keys: &[std::ffi::c_int]) {}

/// 限时鼠标监视：非 Windows 平台无此机制（空实现）。
pub(crate) fn mouse_watch(_on: bool) {}
