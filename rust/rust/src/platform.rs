//! 桌面平台能力的 Rust 原生层（对应 gox-core/platform 契约）。
//!
//! 设计边界：
//!   - 本模块只做「必须有原生窗口 / 系统集成」的能力：窗口运行时控制、
//!     剪贴板图片、屏幕信息、全局快捷键、系统托盘、原生菜单、消息对话框。
//!   - 通知 / 自启动 / 更新器 / 窗口状态持久化 / Shell 打开 / 环境信息
//!     走 Go 侧（系统命令 + 标准库），不进静态库，控制体积。
//!   - 所有 C ABI 用 ffi_guard! 兜底 panic；堆字符串配 *_free 释放。
//!
//! 与 lib.rs 的关系：窗口句柄经 lib.rs 的 with_active_window
//! 访问（Backend 为私有结构），其余能力为进程级单例，独立于具体窗口。

#![cfg(not(target_os = "android"))]

use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::{Arc, Mutex, OnceLock};

use crate::with_active_window;
use winit::dpi::{LogicalPosition, LogicalSize, Position, Size};
use winit::window::Fullscreen;

/// 字符串 → 堆 C 串（NUL 结尾）。含内嵌 NUL 时截断到第一个 NUL。
fn to_cstring(s: String) -> *mut c_char {
    let bytes = s.into_bytes();
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    CString::new(&bytes[..end]).unwrap_or_default().into_raw()
}

fn cstr(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned() }
}

// ===========================================================================
// 1. 窗口运行时控制（gx_window_ctl_*）
// ===========================================================================

#[no_mangle]
pub extern "C" fn gx_window_ctl_set_title(handle: *mut c_void, title: *const c_char) -> c_int {
    crate::ffi_guard!(-1, {
        let t = cstr(title);
        with_active_window(handle, |w| match w {
            Some(w) => { w.set_title(&t); 0 }
            None => -1,
        })
    })
}

#[no_mangle]
pub extern "C" fn gx_window_ctl_set_size(handle: *mut c_void, width: c_int, height: c_int) -> c_int {
    crate::ffi_guard!(-1, {
        if width <= 0 || height <= 0 { return -1; }
        with_active_window(handle, |w| match w {
            Some(w) => { w.request_inner_size(Size::Logical(LogicalSize::new(width as f64, height as f64))); 0 }
            None => -1,
        })
    })
}

#[no_mangle]
pub extern "C" fn gx_window_ctl_set_position(handle: *mut c_void, x: c_int, y: c_int) -> c_int {
    crate::ffi_guard!(-1, {
        with_active_window(handle, |w| match w {
            Some(w) => { w.set_outer_position(Position::Logical(LogicalPosition::new(x as f64, y as f64))); 0 }
            None => -1,
        })
    })
}

/// 显示/隐藏窗口（不销毁）：预热待命窗口的显示开关。
/// 隐藏窗口仍持有 surface 与事件循环，再次显示零初始化成本。
#[no_mangle]
pub extern "C" fn gx_window_ctl_set_visible(handle: *mut c_void, on: c_int) -> c_int {
    crate::ffi_guard!(-1, {
        with_active_window(handle, |w| match w {
            Some(w) => { w.set_visible(on != 0); 0 }
            None => -1,
        })
    })
}

/// 写出边界：out 至少 4 个 c_int，依次为 x/y/width/height（逻辑像素）。
#[no_mangle]
pub extern "C" fn gx_window_ctl_get_bounds(handle: *mut c_void, out: *mut c_int) -> c_int {
    crate::ffi_guard!(-1, {
        if out.is_null() { return -1; }
        with_active_window(handle, |w| match w {
            Some(w) => {
                let pos = w.outer_position().map(|p| p.to_logical::<f64>(w.scale_factor())).unwrap_or_default();
                let size = w.inner_size().to_logical::<f64>(w.scale_factor());
                unsafe {
                    *out = pos.x as c_int;
                    *out.add(1) = pos.y as c_int;
                    *out.add(2) = size.width as c_int;
                    *out.add(3) = size.height as c_int;
                }
                0
            }
            None => -1,
        })
    })
}

#[no_mangle]
pub extern "C" fn gx_window_ctl_maximize(handle: *mut c_void) -> c_int {
    crate::ffi_guard!(-1, {
        with_active_window(handle, |w| match w {
            Some(w) => { w.set_maximized(true); 0 }
            None => -1,
        })
    })
}

#[no_mangle]
pub extern "C" fn gx_window_ctl_minimize(handle: *mut c_void) -> c_int {
    crate::ffi_guard!(-1, {
        with_active_window(handle, |w| match w {
            Some(w) => { w.set_minimized(true); 0 }
            None => -1,
        })
    })
}

#[no_mangle]
pub extern "C" fn gx_window_ctl_restore(handle: *mut c_void) -> c_int {
    crate::ffi_guard!(-1, {
        with_active_window(handle, |w| match w {
            Some(w) => { w.set_maximized(false); w.set_minimized(false); 0 }
            None => -1,
        })
    })
}

#[no_mangle]
pub extern "C" fn gx_window_ctl_set_fullscreen(handle: *mut c_void, on: c_int) -> c_int {
    crate::ffi_guard!(-1, {
        with_active_window(handle, |w| match w {
            Some(w) => {
                // 规避已知问题：winit Fullscreen::Borderless 在 Windows+Vulkan（wgpu 30）
                // 下切换后 swapchain 持续报 SurfaceError::Validation，每帧 acquire 失败、
                // 画面冻结在切换前最后一帧（reconfigure 无法自愈）。
                // 等效实现：无边框窗口铺满显示器（同一套 resize/reconfigure 路径，
                // 与普通拖拽缩放一致，swapchain 稳定），退出时恢复原尺寸与位置。
                static FS_RESTORE: OnceLock<Mutex<Option<(i32, i32, u32, u32)>>> = OnceLock::new();
                let restore = FS_RESTORE.get_or_init(|| Mutex::new(None));
                if on != 0 {
                    if let Some(m) = w.current_monitor() {
                        let p = m.position();
                        let s = m.size();
                        if let Ok(q) = w.outer_position() {
                            // 记 inner 尺寸：退出时 request_inner_size 设置的就是客户区，
                            // 用 outer 尺寸还原会让窗口比原来大一圈边框。
                            let size = w.inner_size();
                            *restore.lock().unwrap() = Some((q.x, q.y, size.width, size.height));
                        }
                        w.set_fullscreen(None);
                        w.set_decorations(false);
                        w.set_outer_position(winit::dpi::PhysicalPosition::new(p.x, p.y));
                        let _ = w.request_inner_size(winit::dpi::PhysicalSize::new(s.width, s.height));
                    } else {
                        // 拿不到显示器信息时退回 winit 全屏（自愈路径仍生效）。
                        w.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    }
                } else {
                    w.set_fullscreen(None);
                    w.set_decorations(true);
                    if let Some((x, y, sw, sh)) = *restore.lock().unwrap() {
                        w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
                        let _ = w.request_inner_size(winit::dpi::PhysicalSize::new(sw, sh));
                    } else {
                        w.set_maximized(true);
                    }
                }
                0
            }
            None => -1,
        })
    })
}

#[no_mangle]
pub extern "C" fn gx_window_ctl_center(handle: *mut c_void) -> c_int {
    crate::ffi_guard!(-1, {
        with_active_window(handle, |w| match w {
            Some(w) => {
                if let Some(monitor) = w.current_monitor() {
                    let screen = monitor.size().to_logical::<f64>(monitor.scale_factor());
                    let win = w.outer_size().to_logical::<f64>(w.scale_factor());
                    let x = (screen.width - win.width) / 2.0;
                    let y = (screen.height - win.height) / 2.0;
                    w.set_outer_position(Position::Logical(LogicalPosition::new(x.max(0.0), y.max(0.0))));
                    0
                } else {
                    -1
                }
            }
            None => -1,
        })
    })
}

// ===========================================================================
// 2. 剪贴板增强（图片 / HTML）—— 复用 lib.rs 的 arboard 实例
// ===========================================================================

#[no_mangle]
pub extern "C" fn gx_clipboard_get_image(out: *mut *mut u8, out_len: *mut c_int) -> c_int {
    crate::ffi_guard!(-1, {
        if out.is_null() || out_len.is_null() { return -1; }
        #[cfg(feature = "clipboard")]
        {
            let got = crate::clipboard()
                .and_then(|c| c.lock().ok())
                .and_then(|mut c| c.get_image().ok());
            match got {
                Some(img) => {
                    // arboard ImageData 是 RGBA8，编码成 PNG 交给 Go（统一格式）。
                    let png = encode_png_rgba(img.width, img.height, &img.bytes);
                    match png {
                        Some(p) => {
                            let boxed = p.into_boxed_slice();
                            let len = boxed.len() as c_int;
                            let ptr = Box::into_raw(boxed) as *mut u8;
                            unsafe { *out = ptr; *out_len = len; }
                            0
                        }
                        None => -1,
                    }
                }
                None => -1,
            }
        }
        #[cfg(not(feature = "clipboard"))]
        { -1 }
    })
}

/// 释放 gx_clipboard_get_image 返回的缓冲。
#[no_mangle]
pub unsafe extern "C" fn gx_clipboard_image_free(ptr: *mut u8, len: c_int) {
    crate::ffi_guard!({
        if !ptr.is_null() && len > 0 {
            drop(Box::from_raw(std::slice::from_raw_parts_mut(ptr, len as usize)));
        }
    })
}

#[no_mangle]
pub extern "C" fn gx_clipboard_set_image(png: *const u8, len: c_int) -> c_int {
    crate::ffi_guard!(-1, {
        if png.is_null() || len <= 0 { return -1; }
        #[cfg(feature = "clipboard")]
        {
            let bytes = unsafe { std::slice::from_raw_parts(png, len as usize) };
            match decode_png_rgba(bytes) {
                Some((w, h, rgba)) => {
                    let img = arboard::ImageData { width: w, height: h, bytes: rgba.into() };
                    match crate::clipboard().and_then(|c| c.lock().ok()).map(|mut c| c.set_image(img)) {
                        Some(Ok(())) => 0,
                        _ => -1,
                    }
                }
                None => -1,
            }
        }
        #[cfg(not(feature = "clipboard"))]
        { let _ = (png, len); -1 }
    })
}

/// 极简 PNG 编解码：借助 tiny-skia 不直接支持 PNG；这里用纯 Rust 手写
/// 最小 PNG 编码器（无压缩 filter=0）+ 解码器（仅支持 filter 0/1/2/3/4）。
/// 避免再引入 image crate 拖大静态库。
mod png {
    use std::io::Write;

    const SIG: &[u8] = &[137, 80, 78, 71, 13, 10, 26, 10];

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], payload: &[u8]) {
        out.write_all(&(payload.len() as u32).to_be_bytes()).unwrap();
        out.write_all(kind).unwrap();
        out.write_all(payload).unwrap();
        let mut crc_input = Vec::with_capacity(4 + payload.len());
        crc_input.extend_from_slice(kind);
        crc_input.extend_from_slice(payload);
        out.write_all(&crc32(&crc_input).to_be_bytes()).unwrap();
    }

    /// 无压缩 PNG（zlib stored block），filter 全 0。
    pub fn encode(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
        if rgba.len() < width * height * 4 { return None; }
        let mut raw = Vec::with_capacity((width * 4 + 1) * height);
        for y in 0..height {
            raw.push(0);
            raw.extend_from_slice(&rgba[y * width * 4..(y + 1) * width * 4]);
        }
        let mut z = Vec::new();
        z.push(0x78); z.push(0x01); // zlib header, no compression
        for chunked in raw.chunks(65535) {
            let final_block = chunked.len() < 65535;
            z.push(if final_block { 1 } else { 0 });
            z.extend_from_slice(&(chunked.len() as u16).to_le_bytes());
            z.extend_from_slice(&(!(chunked.len() as u16)).to_le_bytes());
            z.extend_from_slice(chunked);
        }
        let mut adler = (1u32, 0u32);
        for &b in &raw {
            adler.0 = (adler.0 + b as u32) % 65521;
            adler.1 = (adler.1 + adler.0) % 65521;
        }
        z.extend_from_slice(&((adler.1 << 16) | adler.0).to_be_bytes());

        let mut out = Vec::new();
        out.extend_from_slice(SIG);
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&(width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
        chunk(&mut out, b"IHDR", &ihdr);
        chunk(&mut out, b"IDAT", &z);
        chunk(&mut out, b"IEND", &[]);
        Some(out)
    }

    /// 仅解码本模块 encode 产出的无压缩 PNG（filter 0）。够用于剪贴板互操作。
    pub fn decode(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
        if bytes.len() < 8 || &bytes[..8] != SIG { return None; }
        let mut pos = 8usize;
        let mut width = 0usize; let mut height = 0usize;
        let mut idat = Vec::new();
        while pos + 8 <= bytes.len() {
            let len = u32::from_be_bytes(bytes[pos..pos + 4].try_into().ok()?) as usize;
            let kind = &bytes[pos + 4..pos + 8];
            let end = pos + 8 + len;
            if end > bytes.len() { return None; }
            let payload = &bytes[pos + 8..end];
            if kind == b"IHDR" && payload.len() >= 13 {
                width = u32::from_be_bytes(payload[..4].try_into().ok()?) as usize;
                height = u32::from_be_bytes(payload[4..8].try_into().ok()?) as usize;
                if payload[8] != 8 || payload[9] != 6 { return None; } // 只支持 8-bit RGBA
            } else if kind == b"IDAT" {
                idat.extend_from_slice(payload);
            } else if kind == b"IEND" {
                break;
            }
            pos = end + 4; // 跳过 CRC
        }
        if width == 0 || height == 0 || idat.len() < 6 { return None; }
        // zlib stored block：跳过 2 字节头，逐块拼接。
        let mut raw = Vec::new();
        let mut p = 2usize;
        while p + 5 <= idat.len() {
            let btype = idat[p] & 0x07;
            if btype != 0 { return None; } // 不支持压缩块
            let len = u16::from_le_bytes(idat[p + 1..p + 3].try_into().ok()?) as usize;
            if p + 5 + len > idat.len() { return None; }
            raw.extend_from_slice(&idat[p + 5..p + 5 + len]);
            p += 5 + len;
            if idat[p - 5] & 0x01 != 0 { break; }
        }
        let stride = width * 4 + 1;
        if raw.len() < stride * height { return None; }
        let mut rgba = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            let row = &raw[y * stride + 1..y * stride + stride];
            if row[0] != 0 { return None; } // 只支持 filter 0
            rgba.extend_from_slice(&row[..width * 4]);
        }
        Some((width, height, rgba))
    }
}

fn encode_png_rgba(w: usize, h: usize, rgba: &[u8]) -> Option<Vec<u8>> { png::encode(w, h, rgba) }
fn decode_png_rgba(b: &[u8]) -> Option<(usize, usize, Vec<u8>)> { png::decode(b) }

// ===========================================================================
// 3. 屏幕信息（gx_screen_*）—— JSON 输出
// ===========================================================================

#[no_mangle]
pub extern "C" fn gx_screen_list(handle: *mut c_void) -> *mut c_char {
    crate::ffi_guard!(std::ptr::null_mut(), {
        // 经活跃窗口枚举显示器。winit 0.30 的 monitor 枚举挂在 Window 上，
        // 窗口未创建时返回空列表（Go 侧据此降级）——屏幕查询通常在窗口创建后使用。
        let monitors: Vec<serde_json::Value> = with_active_window(handle, |w| {
            let monitors = match w {
                Some(w) => w.available_monitors().collect::<Vec<_>>(),
                None => Vec::new(),
            };
            let primary = w.and_then(|w| w.current_monitor()).and_then(|m| m.name());
            monitors.iter().enumerate().map(|(i, m)| {
                let scale = m.scale_factor();
                let size = m.size().to_logical::<f64>(scale);
                let pos = m.position().to_logical::<f64>(scale);
                serde_json::json!({
                    "id": i.to_string(),
                    "name": m.name(),
                    "bounds": { "x": pos.x, "y": pos.y, "width": size.width, "height": size.height },
                    "scaleFactor": scale,
                    "primary": primary.as_ref() == m.name().as_ref(),
                })
            }).collect()
        });
        to_cstring(serde_json::Value::Array(monitors).to_string())
    })
}

#[no_mangle]
pub unsafe extern "C" fn gx_screen_free(ptr: *mut c_char) {
    crate::ffi_guard!({
        if !ptr.is_null() { drop(CString::from_raw(ptr)); }
    })
}

// ===========================================================================
// 4. 平台事件回调（统一 JSON 行，供 Go 侧 pump 消费）
// ===========================================================================

type PlatformEventCb = unsafe extern "C" fn(*const c_char, *mut c_void);

/// ctx 以 usize 保存（裸指针非 Send，usize 是），回调时再还原。
static PLAT_CB: OnceLock<Mutex<Option<(PlatformEventCb, usize)>>> = OnceLock::new();

fn plat_cb() -> &'static Mutex<Option<(PlatformEventCb, usize)>> {
    PLAT_CB.get_or_init(|| Mutex::new(None))
}

fn emit_platform_event(json: &str) {
    let guard = plat_cb().lock().unwrap();
    if let Some((cb, ctx)) = *guard {
        let c = CString::new(json).unwrap_or_default();
        unsafe { cb(c.as_ptr(), ctx as *mut c_void) };
    }
}

/// 安装平台事件回调（快捷键 / 托盘点击 / 菜单点击）。传 null 注销。
#[no_mangle]
pub extern "C" fn gx_platform_set_event_cb(cb: Option<PlatformEventCb>, ctx: usize) {
    crate::ffi_guard!({
        let mut g = plat_cb().lock().unwrap();
        *g = cb.map(|c| (c, ctx as usize));
    })
}

// ===========================================================================
// 5. 全局快捷键（gx_hotkey_*）
// ===========================================================================

use global_hotkey::{hotkey::HotKey, GlobalHotKeyEvent, GlobalHotKeyManager};
use std::str::FromStr;

struct HotkeyState {
    mgr: GlobalHotKeyManager,
    /// accelerator 字符串 → HotKey（用于 unregister）
    keys: std::collections::HashMap<String, HotKey>,
    /// HotKey.id → accelerator 字符串（事件回传时定位 Go handler）
    id_to_acc: std::collections::HashMap<u32, String>,
}
// Windows 平台 GlobalHotKeyManager 内含裸指针（非 Send）；全局 Mutex 已串行化访问。
unsafe impl Send for HotkeyState {}
unsafe impl Sync for HotkeyState {}
static HOTKEY: OnceLock<Mutex<Option<HotkeyState>>> = OnceLock::new();

fn hotkey_state() -> &'static Mutex<Option<HotkeyState>> {
    HOTKEY.get_or_init(|| Mutex::new(None))
}

#[no_mangle]
pub extern "C" fn gx_hotkey_register(accelerator: *const c_char) -> c_int {
    crate::ffi_guard!(-1, {
        let acc = cstr(accelerator);
        let hk = match HotKey::from_str(&acc) { Ok(h) => h, Err(_) => return -1 };
        let mut g = hotkey_state().lock().unwrap();
        if g.is_none() {
            // 首次注册：安装全局事件处理器（转发给平台回调）
            GlobalHotKeyEvent::set_event_handler(Some(|ev: GlobalHotKeyEvent| {
                if ev.state == global_hotkey::HotKeyState::Pressed {
                    // 通过 id 反查 accelerator，Go 侧据此精确定位 handler（不依赖 map 迭代序）。
                    let acc = hotkey_state()
                        .lock().ok()
                        .and_then(|g| g.as_ref().and_then(|st| st.id_to_acc.get(&ev.id()).cloned()))
                        .unwrap_or_default();
                    let json = serde_json::json!({
                        "kind": "hotkey",
                        "id": ev.id(),
                        "acc": acc,
                    }).to_string();
                    emit_platform_event(&json);
                }
            }));
            match GlobalHotKeyManager::new() {
                Ok(mgr) => *g = Some(HotkeyState { mgr, keys: std::collections::HashMap::new(), id_to_acc: std::collections::HashMap::new() }),
                Err(_) => return -1,
            }
        }
        let st = g.as_mut().unwrap();
        if st.keys.contains_key(&acc) { return 0; } // 幂等
        match st.mgr.register(hk.clone()) {
            Ok(()) => {
                st.id_to_acc.insert(hk.id(), acc.clone());
                st.keys.insert(acc, hk);
                0
            }
            Err(_) => -1,
        }
    })
}

#[no_mangle]
pub extern "C" fn gx_hotkey_unregister(accelerator: *const c_char) -> c_int {
    crate::ffi_guard!(-1, {
        let acc = cstr(accelerator);
        let mut g = hotkey_state().lock().unwrap();
        match g.as_mut() {
            Some(st) => match st.keys.remove(&acc) {
                Some(hk) => { st.id_to_acc.remove(&hk.id()); let _ = st.mgr.unregister(hk); 0 }
                None => -1,
            },
            None => -1,
        }
    })
}

#[no_mangle]
pub extern "C" fn gx_hotkey_clear() {
    crate::ffi_guard!({
        let mut g = hotkey_state().lock().unwrap();
        if let Some(st) = g.take() {
            let _ = st.mgr.unregister_all(&st.keys.values().cloned().collect::<Vec<_>>());
        }
        GlobalHotKeyEvent::set_event_handler(None::<fn(GlobalHotKeyEvent)>);
    })
}

// ===========================================================================
// 6. 原生消息对话框（gx_dialog_message）—— rfd 异步 API 用 pollster 同步等待
// ===========================================================================

#[no_mangle]
pub extern "C" fn gx_dialog_message(
    title: *const c_char,
    message: *const c_char,
    level: c_int,
) -> c_int {
    crate::ffi_guard!(-1, {
        let t = cstr(title);
        let m = cstr(message);
        use rfd::MessageLevel;
        let lv = match level {
            1 => MessageLevel::Warning,
            2 => MessageLevel::Error,
            3 => MessageLevel::Info,
            _ => MessageLevel::Info,
        };
        // rfd 的 MessageDialog 需要在主线程调用；同步等待其 future。
        let fut = rfd::AsyncMessageDialog::new()
            .set_title(&t)
            .set_description(&m)
            .set_level(lv)
            .show();
        match pollster::block_on(fut) {
            rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes => 0,
            _ => -1,
        }
    })
}

// ===========================================================================
// 7. 系统托盘 + 菜单（gx_tray_* / gx_menu_*）
//    图标走 RGBA（Go 侧用 image/png 解码），避免静态库内置 PNG 解码器。
// ===========================================================================

use muda::{
    accelerator::Accelerator, CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem,
    PredefinedMenuItem, Submenu,
};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

struct TrayState {
    tray: Option<TrayIcon>,
    menu: Option<Menu>,
}
// muda / tray-icon 内部用 Rc，仅在 UI 线程访问；用锁串行化后跨线程传递安全。
unsafe impl Send for TrayState {}
unsafe impl Sync for TrayState {}
static TRAY: OnceLock<Mutex<Option<TrayState>>> = OnceLock::new();
fn tray_state() -> &'static Mutex<Option<TrayState>> { TRAY.get_or_init(|| Mutex::new(None)) }

/// 从 JSON 菜单树构建 muda Menu。JSON 结构：
/// [{"id","label","accelerator","checked","disabled","separator","children":[...]}]
fn build_menu(items: &[serde_json::Value]) -> Result<Menu, ()> {
    let menu = Menu::new();
    for item in items {
        append_menu_item(&menu, item)?;
    }
    Ok(menu)
}

fn append_menu_item(menu: &Menu, item: &serde_json::Value) -> Result<(), ()> {
    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if item.get("separator").and_then(|v| v.as_bool()).unwrap_or(false) {
        let sep = PredefinedMenuItem::separator();
        menu.append(&sep).map_err(|_| ())?;
        return Ok(());
    }
    let label = item.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let disabled = item.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false);
    let checked = item.get("checked").and_then(|v| v.as_bool()).unwrap_or(false);
    let children = item.get("children").and_then(|v| v.as_array());
    let mid = MenuId(id.clone());

    if let Some(children) = children {
        let sub = Submenu::with_id(mid, &label, !disabled);
        for c in children { append_submenu_item(&sub, c)?; }
        menu.append(&sub).map_err(|_| ())?;
    } else if item.get("checked").is_some() {
        let check = CheckMenuItem::with_id(mid, &label, !disabled, checked, None::<Accelerator>);
        menu.append(&check).map_err(|_| ())?;
    } else {
        let accel = item.get("accelerator").and_then(|v| v.as_str());
        let mi = if let Some(a) = accel {
            match Accelerator::try_from(a) {
                Ok(acc) => MenuItem::with_id(mid, &label, !disabled, Some(acc)),
                Err(_) => MenuItem::with_id(mid, &label, !disabled, None),
            }
        } else {
            MenuItem::with_id(mid, &label, !disabled, None)
        };
        menu.append(&mi).map_err(|_| ())?;
    }
    Ok(())
}

fn append_submenu_item(sub: &Submenu, item: &serde_json::Value) -> Result<(), ()> {
    let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if item.get("separator").and_then(|v| v.as_bool()).unwrap_or(false) {
        sub.append(&PredefinedMenuItem::separator()).map_err(|_| ())?;
        return Ok(());
    }
    let label = item.get("label").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let disabled = item.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false);
    let mid = MenuId(id);
    if let Some(children) = item.get("children").and_then(|v| v.as_array()) {
        let s = Submenu::with_id(mid, &label, !disabled);
        for c in children { append_submenu_item(&s, c)?; }
        sub.append(&s).map_err(|_| ())?;
    } else {
        let mi = MenuItem::with_id(mid, &label, !disabled, None);
        sub.append(&mi).map_err(|_| ())?;
    }
    Ok(())
}

/// 创建托盘图标（首次调用创建，后续调用更新）。
/// rgba 为 RGBA8888 字节，w/h 为像素尺寸。
#[no_mangle]
pub extern "C" fn gx_tray_create(
    rgba: *const u8, w: c_int, h: c_int,
    title: *const c_char, menu_json: *const c_char,
) -> c_int {
    crate::ffi_guard!(-1, {
        if rgba.is_null() || w <= 0 || h <= 0 { return -1; }
        let bytes = unsafe { std::slice::from_raw_parts(rgba, (w * h * 4) as usize) }.to_vec();
        let icon = match Icon::from_rgba(bytes, w as u32, h as u32) { Ok(i) => i, Err(_) => return -1 };
        let title = cstr(title);
        let menu_json = cstr(menu_json);
        let items: Vec<serde_json::Value> = if menu_json.is_empty() {
            Vec::new()
        } else {
            match serde_json::from_str(&menu_json) { Ok(v) => v, Err(_) => return -1 }
        };
        let menu = match build_menu(&items) { Ok(m) => m, Err(_) => return -1 };

        let mut g = tray_state().lock().unwrap();
        if let Some(st) = g.as_mut() {
            // 已存在：更新图标 / 标题 / 菜单
            let _ = st.tray.as_ref().map(|t| t.set_icon(Some(icon.clone())));
            let _ = st.tray.as_ref().map(|t| t.set_title(Some(&title)));
            if let Some(t) = st.tray.as_ref() {
                t.set_menu(Some(Box::new(menu.clone())));
            }
            st.menu = Some(menu);
            return 0;
        }
        // 首次：安装事件处理器（托盘点击 + 菜单点击）
        GlobalHotKeyEvent::set_event_handler(None::<fn(GlobalHotKeyEvent)>); // 避免与快捷键 handler 冲突的占位（实际各自独立）
        let tray = TrayIconBuilder::new()
            .with_icon(icon)
            .with_title(title)
            .with_menu(Box::new(menu.clone()))
            .with_menu_on_left_click(true)
            .build();
        let tray = match tray { Ok(t) => t, Err(_) => return -1 };
        *g = Some(TrayState { tray: Some(tray), menu: Some(menu) });
        // 安装事件回调，pump 时统一转发
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(|ev: MenuEvent| {
            emit_platform_event(&serde_json::json!({"kind":"menu","id":ev.id.0}).to_string());
        })));
        TrayIconEvent::set_event_handler(Some(|ev: TrayIconEvent| {
            let kind = match ev {
                TrayIconEvent::Click { .. } => "tray_click",
                _ => "tray_other",
            };
            emit_platform_event(&serde_json::json!({"kind":kind}).to_string());
        }));
        0
    })
}

#[no_mangle]
pub extern "C" fn gx_tray_destroy() {
    crate::ffi_guard!({
        let mut g = tray_state().lock().unwrap();
        *g = None;
        MenuEvent::set_event_handler(None);
        TrayIconEvent::set_event_handler(None::<fn(TrayIconEvent)>);
    })
}

/// 设置应用菜单栏（复用托盘状态里的 menu 槽独立存储）。
struct MenuCell(Option<Menu>);
unsafe impl Send for MenuCell {}
unsafe impl Sync for MenuCell {}
static APP_MENU: OnceLock<Mutex<MenuCell>> = OnceLock::new();
#[no_mangle]
pub extern "C" fn gx_menu_set_app(menu_json: *const c_char) -> c_int {
    crate::ffi_guard!(-1, {
        let j = cstr(menu_json);
        let items: Vec<serde_json::Value> = match serde_json::from_str(&j) { Ok(v) => v, Err(_) => return -1 };
        let menu = match build_menu(&items) { Ok(m) => m, Err(_) => return -1 };
        #[cfg(target_os = "macos")]
        menu.init_for_nsapp();
        #[cfg(not(target_os = "macos"))]
        {
            // Windows/Linux：应用菜单需绑定到窗口；此处仅持有 menu 对象，
            // 事件经 MenuEvent 全局通道转发。Popup 由 gx_menu_popup 处理。
        }
        *APP_MENU.get_or_init(|| Mutex::new(MenuCell(None))).lock().unwrap() = MenuCell(Some(menu));
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(|ev: MenuEvent| {
            emit_platform_event(&serde_json::json!({"kind":"menu","id":ev.id.0}).to_string());
        })));
        0
    })
}

/// 右键菜单：在指定位置弹出（平台差异大，当前仅 macOS 通过 NSView 支持有限，
/// 其它平台返回 -1 由 Go 侧降级）。事件统一走 MenuEvent 通道。
#[no_mangle]
pub extern "C" fn gx_menu_popup(
    handle: *mut c_void, menu_json: *const c_char,
    x: c_int, y: c_int,
) -> c_int {
    crate::ffi_guard!(-1, {
        let j = cstr(menu_json);
        let items: Vec<serde_json::Value> = match serde_json::from_str(&j) { Ok(v) => v, Err(_) => return -1 };
        let menu = match build_menu(&items) { Ok(m) => m, Err(_) => return -1 };
        let _ = (handle, x, y);
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(|ev: MenuEvent| {
            emit_platform_event(&serde_json::json!({"kind":"menu","id":ev.id.0}).to_string());
        })));
        #[cfg(target_os = "windows")]
        {
            // Windows 右键菜单通过窗口 HWND 弹出（需 raw_window_handle）
            use raw_window_handle::HasWindowHandle;
            let shown = with_active_window(handle, |w| {
                match w {
                    Some(w) => {
                        if let Ok(h) = w.window_handle() {
                            if let raw_window_handle::RawWindowHandle::Win32(wh) = h.as_raw() {
                                use muda::ContextMenu;
                                let pos = muda::dpi::Position::Logical(muda::dpi::LogicalPosition::new(x as f64, y as f64));
                                return unsafe { menu.show_context_menu_for_hwnd(wh.hwnd.get() as isize, Some(pos)) };
                            }
                        }
                        false
                    }
                    None => false,
                }
            });
            return if shown { 0 } else { -1 };
        }
        #[cfg(not(target_os = "windows"))]
        { -1 } // Linux/macOS 右键 popup 需 winit 平台扩展，本轮降级为不支持
    })
}

/// 平台事件泵：Go 侧每帧调用一次，把通道里的事件全部转发给 Go。
/// 目前事件由各 set_event_handler 直接回调，此函数保留为将来 channel 模式的入口。
#[no_mangle]
pub extern "C" fn gx_platform_pump() -> c_int {
    crate::ffi_guard!(-1, { 0 })
}
