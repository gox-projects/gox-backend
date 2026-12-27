//! Windows 全局输入捕获：WH_MOUSE_LL / WH_KEYBOARD_LL。
//!
//! 低层钩子回调只做入队；pump() 通过 PeekMessage 驱动钩子投递。
//!
//! 轮询 fallback（GX_GLOBAL_INPUT_POLL=1）：Wine / RDP 会话等环境下 LL 钩子
//! 收不到系统级硬件事件（Wine 只把自身窗口的输入喂给钩子链）。此时改用
//! GetAsyncKeyState + GetCursorPos 轮询——Wine 将其映射到 XQueryKeymap /
//! XQueryPointer，天然全局生效且无需窗口焦点。事件语义与钩子路径一致，
//! key 名对齐 Linux keysym（"F1"/"Escape"/"Space"），宿主端处理分支通用。

use std::ffi::{c_int, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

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
    fn GetCursorPos(pt: *mut POINT) -> c_int;
    fn GetAsyncKeyState(vkey: c_int) -> i16;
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
            // key 名对齐 Linux keysym 风格（"F1"/"Escape"/"Space"…），
            // 宿主端 windows.gx 的热键分支按名字匹配，两平台行为一致。
            enqueue(format!(r#"{{"type":"{}","code":{},"key":"{}","time":{}}}"#, kind, k.scan_code, vk_name(k.vk_code as c_int), super::millis()));
        }
    }
    let h = HOOKS.lock().ok().map(|s| s.1).unwrap_or(0) as *mut c_void;
    unsafe { CallNextHookEx(h, code, w_param, l_param) }
}

pub(crate) fn start() -> bool {
    // 轮询 fallback：GX_GLOBAL_INPUT_POLL=1（Wine / RDP 等无 LL 钩子事件环境）。
    if std::env::var("GX_GLOBAL_INPUT_POLL").ok().as_deref() == Some("1") {
        POLL_MODE.store(true, Ordering::Relaxed);
        return true;
    }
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
    if POLL_MODE.load(Ordering::Relaxed) {
        poll_tick();
        return;
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---- 轮询 fallback 实现 ----

static POLL_MODE: AtomicBool = AtomicBool::new(false);
/// (x, y, 左键按下)。
static POLL_MOUSE: Mutex<(i32, i32, bool)> = Mutex::new((0, 0, false));
/// 已轮询按键的按下状态（与 POLL_VKS 一一对应）。
static POLL_KEYS: Mutex<[bool; POLL_VKS.len()]> = Mutex::new([false; POLL_VKS.len()]);

/// 轮询的虚拟键：F1-F8、Escape、Space（覆盖 Pin 全局热键与框选取消）。
const POLL_VKS: [c_int; 10] = [0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x1B, 0x20];

fn vk_name(vk: c_int) -> &'static str {
    match vk {
        0x70 => "F1",
        0x71 => "F2",
        0x72 => "F3",
        0x73 => "F4",
        0x74 => "F5",
        0x75 => "F6",
        0x76 => "F7",
        0x77 => "F8",
        0x79 => "F9",
        0x7A => "F10",
        0x7B => "F11",
        0x7C => "F12",
        0x1B => "Escape",
        0x20 => "Space",
        0x0D => "Return",
        0x09 => "Tab",
        0x08 => "BackSpace",
        0x2E => "Delete",
        0x25..=0x28 => match vk {
            0x25 => "Left",
            0x26 => "Up",
            0x27 => "Right",
            _ => "Down",
        },
        _ => "unknown",
    }
}

/// 一轮轮询：鼠标位置/左键 + 轮询键上升沿/下降沿 → 事件入队。
fn poll_tick() {
    let now = super::millis();
    let mut pt = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut pt) };
    let ldown = unsafe { GetAsyncKeyState(0x01) } & 0x8000u16 as i16 != 0;
    {
        let mut m = match POLL_MOUSE.lock() { Ok(m) => m, Err(_) => return };
        if pt.x != m.0 || pt.y != m.1 {
            enqueue(format!(r#"{{"type":"mouse_move","x":{},"y":{},"time":{}}}"#, pt.x, pt.y, now));
            m.0 = pt.x;
            m.1 = pt.y;
        }
        if ldown && !m.2 {
            enqueue(format!(r#"{{"type":"mouse_down","x":{},"y":{},"button":0,"time":{}}}"#, pt.x, pt.y, now));
        } else if !ldown && m.2 {
            enqueue(format!(r#"{{"type":"mouse_up","x":{},"y":{},"button":0,"time":{}}}"#, pt.x, pt.y, now));
        }
        m.2 = ldown;
    }
    if let Ok(mut keys) = POLL_KEYS.lock() {
        for (i, &vk) in POLL_VKS.iter().enumerate() {
            let down = unsafe { GetAsyncKeyState(vk) } & 0x8000u16 as i16 != 0;
            if down && !keys[i] {
                enqueue(format!(r#"{{"type":"key_down","code":{},"key":"{}","time":{}}}"#, vk, vk_name(vk), now));
            } else if !down && keys[i] {
                enqueue(format!(r#"{{"type":"key_up","code":{},"key":"{}","time":{}}}"#, vk, vk_name(vk), now));
            }
            keys[i] = down;
        }
    }
}
