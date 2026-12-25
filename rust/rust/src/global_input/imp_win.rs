//! Windows 全局输入捕获：WH_MOUSE_LL / WH_KEYBOARD_LL。
//!
//! 低层钩子回调只做入队；pump() 通过 PeekMessage 驱动钩子投递。

use std::ffi::{c_int, c_void};
use std::sync::Mutex;

use super::enqueue;

#[link(name = "user32")]
extern "system" {
    fn SetWindowsHookExW(id_hook: c_int, lpfn: usize, hmod: *mut c_void, dw_thread_id: u32) -> *mut c_void;
    fn UnhookWindowsHookEx(hhk: *mut c_void) -> c_int;
    fn CallNextHookEx(hhk: *mut c_void, n_code: c_int, w_param: usize, l_param: isize) -> isize;
    fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
    fn PeekMessageW(msg: *mut MSG, hwnd: *mut c_void, min: u32, max: u32, remove: u32) -> c_int;
    fn TranslateMessage(msg: *const MSG) -> c_int;
    fn DispatchMessageW(msg: *const MSG) -> isize;
}

#[repr(C)]
struct POINT { x: i32, y: i32 }
#[repr(C)]
struct MSLLHOOKSTRUCT {
    pt: POINT,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
#[repr(C)]
struct KBDLLHOOKSTRUCT {
    vk_code: u32,
    scan_code: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
#[repr(C)]
struct MSG {
    hwnd: *mut c_void,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: POINT,
    l_private: u32,
}

const WH_KEYBOARD_LL: c_int = 13;
const WH_MOUSE_LL: c_int = 14;
const PM_REMOVE: u32 = 1;
const WM_MOUSEMOVE: usize = 0x0200;
const WM_LBUTTONDOWN: usize = 0x0201;
const WM_LBUTTONUP: usize = 0x0202;
const WM_RBUTTONDOWN: usize = 0x0204;
const WM_RBUTTONUP: usize = 0x0205;
const WM_MBUTTONDOWN: usize = 0x0207;
const WM_MBUTTONUP: usize = 0x0208;
const WM_MOUSEWHEEL: usize = 0x020A;
const WM_KEYDOWN: usize = 0x0100;
const WM_KEYUP: usize = 0x0101;
const WM_SYSKEYDOWN: usize = 0x0104;
const WM_SYSKEYUP: usize = 0x0105;

static HOOKS: Mutex<(usize, usize)> = Mutex::new((0, 0));

extern "system" fn mouse_proc(code: c_int, w_param: usize, l_param: isize) -> isize {
    if code >= 0 {
        let m = unsafe { &*(l_param as *const MSLLHOOKSTRUCT) };
        let now = super::millis();
        let json = match w_param {
            WM_MOUSEMOVE => Some(format!(r#"{{"type":"mouse_move","x":{},"y":{},"time":{}}}"#, m.pt.x, m.pt.y, now)),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                let btn = match w_param { WM_RBUTTONDOWN => 2, WM_MBUTTONDOWN => 1, _ => 0 };
                Some(format!(r#"{{"type":"mouse_down","x":{},"y":{},"button":{},"time":{}}}"#, m.pt.x, m.pt.y, btn, now))
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                let btn = match w_param { WM_RBUTTONUP => 2, WM_MBUTTONUP => 1, _ => 0 };
                Some(format!(r#"{{"type":"mouse_up","x":{},"y":{},"button":{},"time":{}}}"#, m.pt.x, m.pt.y, btn, now))
            }
            WM_MOUSEWHEEL => {
                let delta = ((m.mouse_data as i32) >> 16) * 2; // 120 → 240 归一化步长
                Some(format!(r#"{{"type":"wheel","x":{},"y":{},"delta":{},"time":{}}}"#, m.pt.x, m.pt.y, delta, now))
            }
            _ => None,
        };
        if let Some(json) = json { enqueue(json); }
    }
    let h = HOOKS.lock().ok().map(|s| s.0).unwrap_or(0) as *mut c_void;
    unsafe { CallNextHookEx(h, code, w_param, l_param) }
}

extern "system" fn keyboard_proc(code: c_int, w_param: usize, l_param: isize) -> isize {
    if code >= 0 {
        let k = unsafe { &*(l_param as *const KBDLLHOOKSTRUCT) };
        let kind = match w_param {
            WM_KEYDOWN | WM_SYSKEYDOWN => "key_down",
            WM_KEYUP | WM_SYSKEYUP => "key_up",
            _ => "",
        };
        if !kind.is_empty() {
            enqueue(format!(r#"{{"type":"{}","code":{},"key":"vk{}","time":{}}}"#, kind, k.scan_code, k.vk_code, super::millis()));
        }
    }
    let h = HOOKS.lock().ok().map(|s| s.1).unwrap_or(0) as *mut c_void;
    unsafe { CallNextHookEx(h, code, w_param, l_param) }
}

pub(crate) fn start() -> bool {
    let mut hooks = match HOOKS.lock() { Ok(h) => h, Err(_) => return false };
    if hooks.0 != 0 { return true; }
    let mod_handle = unsafe { GetModuleHandleW(std::ptr::null()) };
    let mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, mouse_proc as usize, mod_handle, 0) };
    let key = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, keyboard_proc as usize, mod_handle, 0) };
    if mouse.is_null() || key.is_null() {
        if !mouse.is_null() { unsafe { UnhookWindowsHookEx(mouse) }; }
        if !key.is_null() { unsafe { UnhookWindowsHookEx(key) }; }
        return false;
    }
    *hooks = (mouse as usize, key as usize);
    true
}

pub(crate) fn stop() {
    let mut hooks = match HOOKS.lock() { Ok(h) => h, Err(_) => return };
    unsafe {
        if hooks.0 != 0 { UnhookWindowsHookEx(hooks.0 as *mut c_void); }
        if hooks.1 != 0 { UnhookWindowsHookEx(hooks.1 as *mut c_void); }
    }
    *hooks = (0, 0);
}

pub(crate) fn pump() {
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
