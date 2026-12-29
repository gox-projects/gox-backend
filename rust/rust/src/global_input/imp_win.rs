//! Windows 全局输入捕获：限时监视（键盘 + 鼠标）+ 热键。
//!
//! 键盘/鼠标均不装常驻 LL 钩子（WH_KEYBOARD_LL 是键盘记录器的定义式特征、
//! 常驻 WH_MOUSE_LL 同属监控类画像，会被杀软家族判定引擎按银狐类木马
//! 处理——360 SilverFox 系误报的直接来源）：
//! - 全局热键（F1-F8）走 gx_hotkey_*（global_hotkey → RegisterHotKey，
//!   正规的应用热键注册，非监控原语）；
//! - 功能活跃期的少量键（录制空格暂停、长截图 Enter/Escape、框选取消）
//!   经 gx_global_input_watch_keys 限时监视：GetAsyncKeyState 只在宿主
//!   明确开启期间轮询指定键，结束即清，非常驻、无全局吞键；
//! - 全局鼠标（取色、工具条拖动、取色 overlay、键鼠可视化）经
//!   gx_global_input_mouse_watch 限时监视：宿主开启期间才安装
//!   WH_MOUSE_LL、结束即卸载——进程常态零钩子。
//!
//! 钩子回调只做入队；专用钩子线程（hook_thread_main）安装 WH_MOUSE_LL 并
//! 密集 GetMessageW 泵消息——LL 钩子响应不受宿主 16ms pump 节奏/负载影响，
//! 避免全系统鼠标延迟。pump() 仍负责热键消息与 watch 轮询。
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
struct MSG {
    hwnd: *mut c_void,
    message: u32,
    w_param: usize,
    l_param: isize,
    time: u32,
    pt: POINT,
    l_private: u32,
}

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

static MOUSE_HOOK: Mutex<usize> = Mutex::new(0);
/// 宿主是否需要全局鼠标事件（限时监视开关）。
static MOUSE_WATCH: AtomicBool = AtomicBool::new(false);
/// 专用钩子线程：装钩子 + 密集 GetMessageW 循环。
/// LL 钩子回调只在安装线程泵消息时被调用——此前挂在宿主 pump 节奏
/// （16ms 间隔 + 宿主忙时更久）上，钩子响应慢会拖慢全系统鼠标响应
/// （点击/拖动明显卡顿）。独立线程不受宿主负载影响。
static HOOK_THREAD: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static HOOK_THREAD_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const WM_APP_HOOK_QUIT: u32 = 0x0400 + 0x7A31;

extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn PostThreadMessageW(id: u32, msg: u32, w_param: usize, l_param: isize) -> c_int;
    fn GetMessageW(msg: *mut MSG, hwnd: *mut c_void, min: u32, max: u32) -> c_int;
}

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
        if MOUSE_WATCH.load(Ordering::Relaxed) {
            if let Some(json) = json { enqueue(json); }
        }
    }
    let h = MOUSE_HOOK.lock().ok().map(|s| *s).unwrap_or(0) as *mut c_void;
    unsafe { CallNextHookEx(h, code, w_param, l_param) }
}

pub(crate) fn start() -> bool {
    // 不再常驻装钩子：全局鼠标由 mouse_watch(true) 按需安装、结束即卸，
    // 进程常态零 LL 钩子。
    if std::env::var("GX_GLOBAL_INPUT_POLL").ok().as_deref() == Some("1") {
        POLL_MODE.store(true, Ordering::Relaxed);
    }
    true
}

/// 限时鼠标监视：开启时专用线程安装 WH_MOUSE_LL 并密集泵消息，关闭即卸。
pub(crate) fn mouse_watch(on: bool) {
    MOUSE_WATCH.store(on, Ordering::Relaxed);
    if POLL_MODE.load(Ordering::Relaxed) {
        return; // 轮询模式无钩子
    }
    let mut th = match HOOK_THREAD.lock() { Ok(t) => t, Err(_) => return };
    if on {
        if th.is_some() && HOOK_THREAD_ID.load(Ordering::Acquire) != 0 {
            return; // 已在运行
        }
        // 清掉可能的残留退出状态后重启线程
        if th.is_some() {
            // 上一线程正在退出，等它结束
            if let Some(h) = th.take() {
                let _ = h.join();
            }
        }
        HOOK_THREAD_ID.store(0, Ordering::Release);
        *th = Some(std::thread::spawn(hook_thread_main));
        // 等钩子装好（拖动/取色需要立刻生效；装钩子本身 <1ms）
        for _ in 0..200 {
            let hook = MOUSE_HOOK.lock().ok().map(|s| *s).unwrap_or(0);
            if hook != 0 { break; }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    } else {
        let id = HOOK_THREAD_ID.load(Ordering::Acquire);
        if id != 0 {
            unsafe { PostThreadMessageW(id, WM_APP_HOOK_QUIT, 0, 0); }
        }
        if let Some(h) = th.take() {
            let _ = h.join(); // 线程退出前完成卸钩
        }
    }
}

fn hook_thread_main() {
    unsafe {
        let id = GetCurrentThreadId();
        HOOK_THREAD_ID.store(id, Ordering::Release);
        let mod_handle = GetModuleHandleW(std::ptr::null());
        let hook = SetWindowsHookExW(WH_MOUSE_LL, mouse_proc as usize, mod_handle, 0);
        if hook.is_null() {
            HOOK_THREAD_ID.store(0, Ordering::Release);
            return;
        }
        if let Ok(mut h) = MOUSE_HOOK.lock() { *h = hook as usize; }
        let mut msg: MSG = std::mem::zeroed();
        // 密集泵循环：LL 钩子回调在本线程处理消息时被调用，
        // 常驻阻塞在 GetMessageW 上，事件即时派发（消息队列空时挂起零开销）。
        loop {
            let r = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
            if r <= 0 || msg.message == WM_APP_HOOK_QUIT as u32 {
                break;
            }
        }
        if let Ok(mut h) = MOUSE_HOOK.lock() {
            if *h != 0 { UnhookWindowsHookEx(*h as *mut c_void); }
            *h = 0;
        }
        HOOK_THREAD_ID.store(0, Ordering::Release);
    }
}

pub(crate) fn stop() {
    MOUSE_WATCH.store(false, Ordering::Relaxed);
    let id = HOOK_THREAD_ID.load(Ordering::Acquire);
    if id != 0 {
        unsafe { PostThreadMessageW(id, WM_APP_HOOK_QUIT, 0, 0); }
    }
    if let Ok(mut th) = HOOK_THREAD.lock() {
        if let Some(h) = th.take() {
            let _ = h.join();
        }
    }
}

pub(crate) fn pump() {
    if POLL_MODE.load(Ordering::Relaxed) {
        poll_tick();
        // 轮询模式（Wine）下限时键位监视同样生效（POLL 表之外的键，如键鼠
        // 可视化浮窗的扩展键表）
        watch_tick();
        return;
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // 限时键位监视（宿主 gx_global_input_watch_keys 开启期间才轮询）
    watch_tick();
}

// ---- 限时键位监视 ----

/// 宿主明确开启的监视键列表（VK 码）。空 = 无监视（常态）。
static WATCH: Mutex<Vec<c_int>> = Mutex::new(Vec::new());
/// 监视键的按下状态（与 WATCH 一一对应）。
static WATCH_STATE: Mutex<Vec<bool>> = Mutex::new(Vec::new());

pub(crate) fn watch_set(keys: &[c_int]) {
    if let (Ok(mut w), Ok(mut s)) = (WATCH.lock(), WATCH_STATE.lock()) {
        *w = keys.to_vec();
        *s = vec![false; keys.len()];
    }
}

/// 一轮监视：仅轮询宿主指定的键，上升/下降沿发 key 事件。
/// 无鼠标部分——鼠标走 LL 钩子；无键盘钩子。
fn watch_tick() {
    let keys = match WATCH.lock() { Ok(w) => w.clone(), Err(_) => return };
    if keys.is_empty() {
        return;
    }
    let now = super::millis();
    if let Ok(mut state) = WATCH_STATE.lock() {
        for (i, &vk) in keys.iter().enumerate() {
            let down = unsafe { GetAsyncKeyState(vk) } & 0x8000u16 as i16 != 0;
            if i >= state.len() {
                break;
            }
            if down && !state[i] {
                enqueue(format!(r#"{{"type":"key_down","code":{},"key":"{}","time":{}}}"#, vk, vk_name(vk), now));
            } else if !down && state[i] {
                enqueue(format!(r#"{{"type":"key_up","code":{},"key":"{}","time":{}}}"#, vk, vk_name(vk), now));
            }
            state[i] = down;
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
        // 字母 / 数字：键鼠可视化浮窗显示用
        0x41..=0x5A => match vk {
            0x41 => "A", 0x42 => "B", 0x43 => "C", 0x44 => "D", 0x45 => "E",
            0x46 => "F", 0x47 => "G", 0x48 => "H", 0x49 => "I", 0x4A => "J",
            0x4B => "K", 0x4C => "L", 0x4D => "M", 0x4E => "N", 0x4F => "O",
            0x50 => "P", 0x51 => "Q", 0x52 => "R", 0x53 => "S", 0x54 => "T",
            0x55 => "U", 0x56 => "V", 0x57 => "W", 0x58 => "X", 0x59 => "Y",
            _ => "Z",
        },
        0x30..=0x39 => match vk {
            0x30 => "0", 0x31 => "1", 0x32 => "2", 0x33 => "3", 0x34 => "4",
            0x35 => "5", 0x36 => "6", 0x37 => "7", 0x38 => "8", _ => "9",
        },
        _ => "unknown",
    }
}

/// 一轮轮询：鼠标位置/左键（仅 mouse_watch 开启期间）+ 轮询键边沿 → 事件入队。
fn poll_tick() {
    let now = super::millis();
    let mut pt = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut pt) };
    // 鼠标事件仅在宿主限时监视期间产生（与钩子路径语义一致，常态零监控）
    if MOUSE_WATCH.load(Ordering::Relaxed) {
        let ldown = unsafe { GetAsyncKeyState(0x01) } & 0x8000u16 as i16 != 0;
        if let Ok(mut m) = POLL_MOUSE.lock() {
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
