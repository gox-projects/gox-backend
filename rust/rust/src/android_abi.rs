//! Android C ABI（BACKEND_ARCHITECTURE_V2 阶段 5 的 Go Framework 集成层）。
//!
//! 宿主 = Go x/mobile NativeActivity（保留生命周期/Choreographer/touch 全部
//! 平台能力），本 ABI 只注入"渲染内核"：Go 拿到 ANativeWindow* 后构造
//! AndroidSurface + Renderer，再把场景指令流（binprotocol，与桌面 draw 协议
//! 同一份 GRX3 编码）apply 进镜像并 render/present。
//!
//! 与桌面 gx_window_* 的关系：桌面走 winit pump_events 事件循环；Android 的
//! 帧时机由宿主 paintClock（Choreographer vsync）驱动，因此这里不做队列/
//! 事件循环，只有"同步 apply + render"两条直通路径——帧调度留在 Go 侧
//! （FrameScheduler dirty 门控），Rust 侧零状态膨胀。
//!
//! 指针契约与 android_surface.rs 一致：ANativeWindow* 由宿主管理生命周期，
//! surface 重建时必须调 gx_android_set_window 换新指针（或销毁重建）。

use crate::android_surface::AndroidSurface;
use crate::render::{gpu_probe, Renderer};
use std::ffi::{c_char, c_int, c_uchar, c_void, CString};
use std::sync::{Arc, Mutex};

/// 诊断探针结果缓存：gx_android_diag 每次调用重新探测并覆盖，返回指针在
/// 下次调用前有效。用 Mutex 保证跨线程调用安全（Go 侧从 UI 按钮触发）。
static DIAG_BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// V2 初始化 panic 详情缓冲：Android 真机 stderr 不可见，panic 的位置与
/// 消息经这里记录，gx_android_diag 传回宿主诊断弹窗——否则 catch_unwind
/// 把 panic 吞成 NULL 后，真机上完全无从知道挂在哪一步。
static INIT_ERR: Mutex<String> = Mutex::new(String::new());

fn record_init_err(s: &str) {
    let mut g = INIT_ERR.lock().expect("init-err lock");
    if g.len() > 4000 {
        g.clear();
        g.push_str("...（更早记录已截断）...\n");
    }
    g.push_str(s);
    g.push('\n');
}

fn panic_payload_str(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// 安装进程级 panic hook：把 panic 位置与消息记入 INIT_ERR（诊断弹窗可见），
/// 同时保留 stderr 输出（接 adb 时仍可见）。不改变 panic 继续传播的语义。
fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "<unknown loc>".to_string());
        let msg = panic_payload_str(info.payload());
        record_init_err(&format!("[panic] {} — {}", loc, msg));
        eprintln!("[gx-android] PANIC {} — {}", loc, msg);
    }));
}

/// Go 宿主持有的渲染句柄：surface provider + 渲染内核成对存放。
/// Renderer 放 Option 以支持"surface 重建期短暂无渲染器"（lifecycle 窗口）。
pub struct AndroidHost {
    surface: Arc<AndroidSurface>,
    renderer: Mutex<Option<Renderer>>,
}

/// 诊断探针：主动枚举 wgpu 后端/适配器/设备，返回可读诊断串（UTF-8，非空结尾）。
/// 每次调用重新探测并覆盖 DIAG_BUF；返回的指针在下次调用前有效。
/// 供 Go 侧"诊断按钮"调用，定位 V2 初始化失败、走 GLES 回退的确切原因。
#[no_mangle]
pub extern "C" fn gx_android_diag() -> *const c_char {
    // 关键：panic 日志前置。V2 初始化失败原因是最先要看的根因，若追加在
    // gpu_probe 长串末尾，会被诊断弹窗底部裁掉看不到（真机已复现）。
    let mut text = String::new();
    {
        let e = INIT_ERR.lock().expect("init-err lock");
        if !e.is_empty() {
            text.push_str("=== V2 初始化 panic 日志 ===\n");
            text.push_str(&e);
            text.push_str("\n");
        }
    }
    text.push_str(&gpu_probe());
    let mut buf = DIAG_BUF.lock().expect("diag lock");
    buf.clear();
    buf.extend_from_slice(text.as_bytes());
    buf.push(0); // NUL 结尾，C.GoString 安全
    buf.as_ptr() as *const c_char
}

/// 构造渲染宿主：注入 ANativeWindow* 并初始化 wgpu（Vulkan/GLES 自动选后端）。
/// 同步阻塞完成（adapter/device 请求），宿主应在与 surface 绑定的线程调用。
/// 返回 NULL 表示 wgpu 初始化失败（日志已输出，宿主可重试或回退）。
#[no_mangle]
pub extern "C" fn gx_android_new(
    native_window: *mut c_void,
    width: c_int,
    height: c_int,
    dpr: f32,
) -> *mut AndroidHost {
    if native_window.is_null() || width <= 0 || height <= 0 {
        eprintln!("[gx-android] gx_android_new: 非法参数（空句柄或非正尺寸）");
        return std::ptr::null_mut();
    }
    let surface = Arc::new(AndroidSurface::from_native_window(
        native_window,
        width as u32,
        height as u32,
        dpr,
        Box::new(|| {}), // request_redraw：Android 的帧时机由宿主 paintClock 驱动，无需回调
    ));
    // wgpu 在无 GPU 的 Android 环境（如 swiftshader/TCG 模拟器）下
    // request_adapter/request_device 可能返回 None，Renderer::new 内部用
    // expect() 会 panic。绝不能让它穿越 FFI 崩掉整个 native 进程——否则
    // 宿主侧 GLES 回退路径永远没机会执行（现象=启动即黑屏/闪退）。
    // 这里捕获 panic，转成 NULL 返回给 Go 侧触发回退；panic 详情记入
    // INIT_ERR 经 gx_android_diag 传回诊断弹窗（真机 stderr 不可见）。
    static HOOK: std::sync::Once = std::sync::Once::new();
    HOOK.call_once(install_panic_hook);
    let surface_for_init = surface.clone();
    let renderer = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        pollster::block_on(Renderer::new(surface_for_init))
    })) {
        Ok(r) => r,
        Err(payload) => {
            let detail = panic_payload_str(&*payload);
            record_init_err(&format!("[gx_android_new] Renderer::new panic: {}", detail));
            eprintln!("[gx-android] gx_android_new: wgpu 初始化 panic（{}），返回 NULL 触发宿主回退", detail);
            return std::ptr::null_mut();
        }
    };
    let host = Box::new(AndroidHost {
        surface,
        renderer: Mutex::new(Some(renderer)),
    });
    Box::into_raw(host)
}

/// 提交一帧场景指令流（binprotocol / GRX3 编码，与 gx_window_draw 同协议）。
/// 返回 0=ok，1=参数错，2=渲染器不可用（surface 重建窗口期，宿主应重试）。
#[no_mangle]
pub extern "C" fn gx_android_apply(
    host: *mut AndroidHost,
    buf: *const c_uchar,
    len: c_int,
) -> c_int {
    if host.is_null() || buf.is_null() || len <= 0 {
        return 1;
    }
    let h = unsafe { &*host };
    let mut g = match h.renderer.lock() {
        Ok(g) => g,
        Err(_) => return 2,
    };
    let r = match g.as_mut() {
        Some(r) => r,
        None => return 2,
    };
    let slice = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    if r.apply_frame(slice) {
        0
    } else {
        // apply_frame false：镜像重建需要 FullSync（与桌面语义一致）。
        3
    }
}

/// 渲染并 present 当前镜像（宿主在 paint 时机调用；同步直通，无内部队列）。
/// 返回 0=ok，2=渲染器不可用。
#[no_mangle]
pub extern "C" fn gx_android_render(host: *mut AndroidHost) -> c_int {
    if host.is_null() {
        return 1;
    }
    let h = unsafe { &*host };
    let mut g = match h.renderer.lock() {
        Ok(g) => g,
        Err(_) => return 2,
    };
    match g.as_mut() {
        Some(r) => {
            if r.render_now() { 0 } else { 3 }
        }
        None => 2,
    }
}

/// surface 尺寸变化（宿主 size 事件）：resize 渲染目标。
#[no_mangle]
pub extern "C" fn gx_android_resize(
    host: *mut AndroidHost,
    width: c_int,
    height: c_int,
    dpr: f32,
) -> c_int {
    if host.is_null() || width <= 0 || height <= 0 {
        return 1;
    }
    let h = unsafe { &*host };
    h.surface.resize(width as u32, height as u32, dpr);
    let mut g = match h.renderer.lock() {
        Ok(g) => g,
        Err(_) => return 2,
    };
    if let Some(r) = g.as_mut() {
        r.resize(width as u32, height as u32);
    }
    0
}

/// lifecycle surface 重建：换新 ANativeWindow 指针并重建渲染器（旧 GPU 资源
/// 随旧 Renderer 一并释放）。返回 0=ok。
#[no_mangle]
pub extern "C" fn gx_android_set_window(
    host: *mut AndroidHost,
    native_window: *mut c_void,
    width: c_int,
    height: c_int,
) -> c_int {
    if host.is_null() || native_window.is_null() || width <= 0 || height <= 0 {
        return 1;
    }
    let h = unsafe { &*host };
    h.surface.set_native_window(native_window, width as u32, height as u32);
    let surface = h.surface.clone();
    let renderer = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        pollster::block_on(Renderer::new(surface))
    })) {
        Ok(r) => r,
        Err(payload) => {
            let detail = panic_payload_str(&*payload);
            record_init_err(&format!("[gx_android_set_window] Renderer::new panic: {}", detail));
            eprintln!("[gx-android] gx_android_set_window: wgpu 重建 panic（{}），保留旧渲染器", detail);
            return 3;
        }
    };
    let mut g = match h.renderer.lock() {
        Ok(g) => g,
        Err(_) => return 2,
    };
    *g = Some(renderer);
    0
}

/// 销毁渲染宿主（GPU 资源随 Renderer drop 释放；ANativeWindow 由宿主释放）。
#[no_mangle]
pub extern "C" fn gx_android_destroy(host: *mut AndroidHost) {
    if host.is_null() {
        return;
    }
    unsafe {
        drop(Box::from_raw(host));
    }
}

/// 从当前宿主 renderer 导出最近一帧的命中元数据（全节点布局盒 + 实测尺寸），
/// 供 Go 侧构造 gxscene.HitBox —— 取代旧 Skia CPU 光栅化命中框。
///
/// 纯只读视图：不重新布局、不 present；命中盒来自 render_now 后的 display 快照，
/// measured 为 "take"（取走即清空，避免重复回流）。返回的 C 串由调用方用
/// gx_android_meta_free 释放。JSON：
///   {"hits":[[x,y,w,h,nid,clipX,clipY,clipW,clipH,hasClip,cursor],...],
///    "measured":[[nid,w,h],...]}
/// 无渲染器 / 无帧时返回空串（Go 侧据此保留上一帧命中框）。
#[no_mangle]
pub extern "C" fn gx_android_frame_meta(host: *mut AndroidHost) -> *mut c_char {
    if host.is_null() {
        return CString::default().into_raw();
    }
    let h = unsafe { &*host };
    let mut g = match h.renderer.lock() {
        Ok(g) => g,
        Err(_) => return CString::default().into_raw(),
    };
    let r = match g.as_mut() {
        Some(r) => r,
        None => return CString::default().into_raw(),
    };
    // 命中盒 JSON（全节点，含裁剪/cursor），去掉外层 {"boxes":...} 包装。
    let hits_raw = r.android_hit_boxes_json();
    let hits = hits_raw
        .strip_prefix("{\"boxes\":")
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or("[]");
    // 实测尺寸回流（take 语义）。
    let measured = r.take_measured();
    let measured_rows: Vec<serde_json::Value> = measured
        .iter()
        .map(|(nid, w, h)| serde_json::json!([nid.to_string(), w, h]))
        .collect();
    let out = format!(
        "{{\"hits\":{},\"measured\":{}}}",
        hits,
        serde_json::to_string(&measured_rows).unwrap_or_else(|_| "[]".into())
    );
    CString::new(out).unwrap_or_default().into_raw()
}

/// 释放 gx_android_frame_meta 返回的 C 串。
#[no_mangle]
pub unsafe extern "C" fn gx_android_meta_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
}

/// C ABI 版本探针（供 Go 侧 InitBackend 预检静态库/符号是否齐全）。
/// 返回静态 'static 字符串，Go 侧只读取、不释放。
#[no_mangle]
pub extern "C" fn gx_android_version() -> *const std::os::raw::c_char {
    b"gxbackend-android 0.2.0\0".as_ptr() as *const std::os::raw::c_char
}
