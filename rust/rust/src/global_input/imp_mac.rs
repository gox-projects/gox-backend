//! macOS 全局输入捕获：CGEventTap（kCGHIDEventTap, listen-only）。
//!
//! 需要辅助功能权限（Accessibility）。后台 RunLoop 线程只做入队，
//! 事件派发在宿主 gx_global_input_pump 调用线程，与其他平台一致。

use std::ffi::{c_char, c_void};
use std::sync::Mutex;

use super::enqueue;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGEventTapCreate(
        tap: u32, place: u32, options: u32, events_of_interest: u64,
        callback: unsafe extern "C" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> *mut c_void,
        user_info: *mut c_void,
    ) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventGetType(event: *mut c_void) -> u32;
    fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
    fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFMachPortCreateRunLoopSource(alloc: *mut c_void, port: *mut c_void, order: i64) -> *mut c_void;
    fn CFMachPortInvalidate(port: *mut c_void);
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRemoveSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: *mut c_void);
    fn CFRelease(cf: *mut c_void);
    static kCFRunLoopDefaultMode: *const c_void;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint { x: f64, y: f64 }

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_HEAD_INSERT_EVENT_TAP: u32 = 0;
const K_CG_EVENT_TAP_OPTION_LISTEN_ONLY: u32 = 1;
const MASK: u64 = (1u64 << 28) - 1; // 覆盖 CGEventType 0..27

const EV_LEFT_DOWN: u32 = 1;
const EV_LEFT_UP: u32 = 2;
const EV_RIGHT_DOWN: u32 = 3;
const EV_RIGHT_UP: u32 = 4;
const EV_MOUSE_MOVED: u32 = 5;
const EV_LEFT_DRAGGED: u32 = 6;
const EV_RIGHT_DRAGGED: u32 = 7;
const EV_OTHER_DOWN: u32 = 25;
const EV_OTHER_UP: u32 = 26;
const EV_OTHER_DRAGGED: u32 = 27;
const EV_KEY_DOWN: u32 = 10;
const EV_KEY_UP: u32 = 11;
const EV_SCROLL_WHEEL: u32 = 22;

const FIELD_MOUSE_BUTTON: u32 = 3; // kCGMouseEventButtonNumber
const FIELD_KEYCODE: u32 = 9;      // kCGKeyboardEventKeycode
const FIELD_SCROLL_DELTA: u32 = 11; // kCGScrollWheelEventDeltaAxis1

static STATE: Mutex<Option<State>> = Mutex::new(None);

struct State {
    port: *mut c_void,
    source: *mut c_void,
    runloop: *mut c_void,
}
unsafe impl Send for State {}

unsafe extern "C" fn tap_cb(
    _proxy: *mut c_void, ty: u32, event: *mut c_void, _user_info: *mut c_void,
) -> *mut c_void {
    if !event.is_null() {
        let pos = CGEventGetLocation(event);
        let x = pos.x as i32;
        let y = pos.y as i32;
        let now = super::millis();
        let json = match ty {
            EV_MOUSE_MOVED | EV_LEFT_DRAGGED | EV_RIGHT_DRAGGED | EV_OTHER_DRAGGED => {
                Some(format!(r#"{{"type":"mouse_move","x":{},"y":{},"time":{}}}"#, x, y, now))
            }
            EV_LEFT_DOWN | EV_RIGHT_DOWN | EV_OTHER_DOWN => {
                let btn = if ty == EV_RIGHT_DOWN { 1 } else { CGEventGetIntegerValueField(event, FIELD_MOUSE_BUTTON) as i32 };
                Some(format!(r#"{{"type":"mouse_down","x":{},"y":{},"button":{},"time":{}}}"#, x, y, btn, now))
            }
            EV_LEFT_UP | EV_RIGHT_UP | EV_OTHER_UP => {
                let btn = if ty == EV_RIGHT_UP { 1 } else { CGEventGetIntegerValueField(event, FIELD_MOUSE_BUTTON) as i32 };
                Some(format!(r#"{{"type":"mouse_up","x":{},"y":{},"button":{},"time":{}}}"#, x, y, btn, now))
            }
            EV_SCROLL_WHEEL => {
                let delta = CGEventGetIntegerValueField(event, FIELD_SCROLL_DELTA);
                Some(format!(r#"{{"type":"wheel","x":{},"y":{},"delta":{},"time":{}}}"#, x, y, delta, now))
            }
            EV_KEY_DOWN | EV_KEY_UP => {
                let kind = if ty == EV_KEY_DOWN { "key_down" } else { "key_up" };
                let code = CGEventGetIntegerValueField(event, FIELD_KEYCODE);
                Some(format!(r#"{{"type":"{}","code":{},"key":"vk{}","time":{}}}"#, kind, code, code, now))
            }
            _ => None,
        };
        if let Some(json) = json { enqueue(json); }
    }
    event // listen-only 必须原样返回
}

pub(crate) fn start() -> bool {
    let mut slot = match STATE.lock() { Ok(s) => s, Err(_) => return false };
    if slot.is_some() { return true; }
    unsafe {
        let port = CGEventTapCreate(K_CG_HID_EVENT_TAP, K_CG_HEAD_INSERT_EVENT_TAP, K_CG_EVENT_TAP_OPTION_LISTEN_ONLY, MASK, tap_cb, std::ptr::null_mut());
        if port.is_null() { return false; }
        let source = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), port, 0);
        if source.is_null() {
            CFRelease(port);
            return false;
        }
        // 在主循环之外的专用线程跑 CFRunLoop，避免阻塞宿主；
        // 裸指针以 usize 跨线程传递（*mut c_void 非 Send）。
        let (tx, rx) = std::sync::mpsc::channel();
        let (port_u, source_u) = (port as usize, source as usize);
        std::thread::spawn(move || {
            let rl = CFRunLoopGetCurrent();
            CFRunLoopAddSource(rl, source_u as *mut c_void, kCFRunLoopDefaultMode);
            CGEventTapEnable(port_u as *mut c_void, true);
            let _ = tx.send(rl as usize);
            CFRunLoopRun();
        });
        let Ok(runloop_u) = rx.recv() else { return false; };
        *slot = Some(State {
            port: port_u as *mut c_void,
            source: source_u as *mut c_void,
            runloop: runloop_u as *mut c_void,
        });
    }
    true
}

pub(crate) fn stop() {
    let mut slot = match STATE.lock() { Ok(s) => s, Err(_) => return };
    if let Some(st) = slot.take() {
        unsafe {
            CGEventTapEnable(st.port, false);
            CFRunLoopStop(st.runloop);
            CFRunLoopRemoveSource(st.runloop, st.source, kCFRunLoopDefaultMode);
            CFMachPortInvalidate(st.port);
            CFRelease(st.source);
            CFRelease(st.port);
        }
    }
}

pub(crate) fn pump() {}

/// 限时键位监视：非 Windows 平台无此机制（空实现，热键/平台钩子照旧）。
pub(crate) fn watch_set(_keys: &[std::ffi::c_int]) {}

/// 限时鼠标监视：非 Windows 平台无此机制（空实现）。
pub(crate) fn mouse_watch(_on: bool) {}
