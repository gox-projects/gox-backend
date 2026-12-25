//! macOS 实现：CoreGraphics 抓屏（CGDisplayCreateImage / CGWindowListCreateImage）
//! 与窗口枚举（CGWindowListCopyWindowInfo）。
//!
//! 需要注意 macOS TCC「屏幕录制」权限：无授权时抓屏返回空/黑，本模块仍保证
//! 不崩溃、返回明确错误码；应用需在 Info.plist 声明 NSScreenCaptureUsageDescription。

use std::ffi::{c_char, c_int, c_void};

use super::{CaptureFrame, ScreenInfo, WindowInfo};

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint { x: f64, y: f64 }
#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize { width: f64, height: f64 }
#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect { origin: CGPoint, size: CGSize }

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGMainDisplayID() -> u32;
    fn CGGetActiveDisplayList(max_displays: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayCreateImage(display: u32) -> *mut c_void;
    fn CGWindowListCreateImage(
        screen_bounds: CGRect, option: u32, window_id: u32, image_options: u32,
    ) -> *mut c_void;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window_id: u32) -> *mut c_void;
    fn CGDataProviderCopyData(provider: *mut c_void) -> *mut c_void;
    fn CGImageGetWidth(image: *mut c_void) -> usize;
    fn CGImageGetHeight(image: *mut c_void) -> usize;
    fn CGImageGetDataProvider(image: *mut c_void) -> *mut c_void;
    fn CGImageGetBytesPerRow(image: *mut c_void) -> usize;
    fn CGImageGetBitmapInfo(image: *mut c_void) -> u32;
    fn CGImageGetBitsPerComponent(image: *mut c_void) -> usize;

    static kCGWindowNumber: *const c_void;
    static kCGWindowName: *const c_void;
    static kCGWindowOwnerName: *const c_void;
    static kCGWindowOwnerPID: *const c_void;
    static kCGWindowBounds: *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFRelease(cf: *mut c_void);
    fn CFDataGetBytePtr(data: *mut c_void) -> *const u8;
    fn CFDataGetLength(data: *mut c_void) -> isize;
    fn CFArrayGetCount(arr: *mut c_void) -> isize;
    fn CFArrayGetValueAtIndex(arr: *mut c_void, idx: isize) -> *mut c_void;
    fn CFDictionaryGetValue(dict: *mut c_void, key: *const c_void) -> *mut c_void;
    fn CFStringGetCString(s: *mut c_void, buf: *mut c_char, size: isize, encoding: u32) -> c_int;
    fn CFNumberGetValue(num: *mut c_void, the_type: c_int, value: *mut c_void) -> c_int;
    fn CFStringCreateWithCString(alloc: *mut c_void, s: *const c_char, encoding: u32) -> *mut c_void;
}

const UTF8_ENCODING: u32 = 0x0800_0100; // kCFStringEncodingUTF8
const CF_NUMBER_SINT32: c_int = 3;
const CF_NUMBER_FLOAT64: c_int = 11;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING: u32 = 1 << 1;
const ALPHA_INFO_MASK: u32 = 0x1F;
const BYTE_ORDER_MASK: u32 = 0x7000;
const BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
const BYTE_ORDER_32_BIG: u32 = 4 << 12;

fn cf_string(s: *mut c_void) -> String {
    if s.is_null() { return String::new(); }
    let mut buf = [0u8; 1024];
    let ok = unsafe {
        CFStringGetCString(s, buf.as_mut_ptr() as *mut c_char, buf.len() as isize, UTF8_ENCODING)
    };
    if ok == 0 { return String::new(); }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

fn cf_number_i32(n: *mut c_void) -> Option<i32> {
    if n.is_null() { return None; }
    let mut v: i32 = 0;
    if unsafe { CFNumberGetValue(n, CF_NUMBER_SINT32, &mut v as *mut _ as *mut c_void) } != 0 {
        Some(v)
    } else {
        None
    }
}

fn cf_number_f64(n: *mut c_void) -> Option<f64> {
    if n.is_null() { return None; }
    let mut v: f64 = 0.0;
    if unsafe { CFNumberGetValue(n, CF_NUMBER_FLOAT64, &mut v as *mut _ as *mut c_void) } != 0 {
        Some(v)
    } else {
        None
    }
}

/// CGImage → RGBA8（自顶向下）。支持 8bpc / 32bpp 的常见 BGRA 与 RGBA 布局。
fn cgimage_to_frame(img: *mut c_void) -> Option<CaptureFrame> {
    if img.is_null() { return None; }
    let w = unsafe { CGImageGetWidth(img) };
    let h = unsafe { CGImageGetHeight(img) };
    let bpc = unsafe { CGImageGetBitsPerComponent(img) };
    let bpr = unsafe { CGImageGetBytesPerRow(img) };
    let info = unsafe { CGImageGetBitmapInfo(img) };
    let provider = unsafe { CGImageGetDataProvider(img) };
    let data = unsafe { CGDataProviderCopyData(provider) };
    if data.is_null() { return None; }
    let bytes = unsafe { std::slice::from_raw_parts(CFDataGetBytePtr(data), CFDataGetLength(data) as usize) };
    let alpha = info & ALPHA_INFO_MASK;
    let order = info & BYTE_ORDER_MASK;

    let mut rgba = vec![0u8; w * h * 4];
    if bpc == 8 && bpr >= w * 4 {
        for y in 0..h {
            let row = &bytes[y * bpr..y * bpr + w * 4];
            for x in 0..w {
                let p = &row[x * 4..x * 4 + 4];
                let px = match order {
                    BYTE_ORDER_32_LITTLE => u32::from_le_bytes([p[0], p[1], p[2], p[3]]),
                    BYTE_ORDER_32_BIG => u32::from_be_bytes([p[0], p[1], p[2], p[3]]),
                    _ => {
                        // 默认按主机字节序；Apple Silicon 为小端
                        u32::from_ne_bytes([p[0], p[1], p[2], p[3]])
                    }
                };
                // alpha 位置：First → A 在高位（BGRA）；Last → A 在低位（RGBA）
                let first = matches!(alpha, 2 | 4 | 6);
                let (r, g, b) = if first {
                    (((px >> 16) & 0xff) as u8, ((px >> 8) & 0xff) as u8, (px & 0xff) as u8)
                } else {
                    (((px >> 24) & 0xff) as u8, ((px >> 16) & 0xff) as u8, ((px >> 8) & 0xff) as u8)
                };
                let o = (y * w + x) * 4;
                rgba[o] = r;
                rgba[o + 1] = g;
                rgba[o + 2] = b;
                rgba[o + 3] = 255;
            }
        }
    }
    unsafe { CFRelease(data) };
    if w == 0 || h == 0 || rgba.len() != w * h * 4 {
        return None;
    }
    Some(CaptureFrame { width: w, height: h, rgba })
}

pub(crate) fn screens() -> Vec<ScreenInfo> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    let ok = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if ok != 0 {
        return Vec::new();
    }
    let main = unsafe { CGMainDisplayID() };
    let mut out = Vec::new();
    for &id in &ids[..(count as usize).min(ids.len())] {
        let r = unsafe { CGDisplayBounds(id) };
        let w = r.size.width.max(0.0) as i32;
        let h = r.size.height.max(0.0) as i32;
        if w > 0 && h > 0 {
            out.push(ScreenInfo {
                name: format!("Display-{}", id),
                x: r.origin.x as i32,
                y: r.origin.y as i32,
                width: w,
                height: h,
                scale_factor: 1.0,
                primary: id == main,
            });
        }
    }
    out
}

pub(crate) fn windows() -> Vec<WindowInfo> {
    let arr = unsafe {
        CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        )
    };
    if arr.is_null() { return Vec::new(); }
    let n = unsafe { CFArrayGetCount(arr) };
    let mut out = Vec::new();
    for i in 0..n {
        let dict = unsafe { CFArrayGetValueAtIndex(arr, i) };
        if dict.is_null() { continue; }
        let num = unsafe { CFDictionaryGetValue(dict, kCGWindowNumber) };
        let wid = match cf_number_i32(num) {
            Some(v) if v > 0 => v as u64,
            _ => continue,
        };
        let bounds = unsafe { CFDictionaryGetValue(dict, kCGWindowBounds) };
        let (x, y, w, h) = if !bounds.is_null() {
            let key = |name: &str| -> *mut c_void {
                std::ffi::CString::new(name).ok().map(|cs| {
                    let s = unsafe { CFStringCreateWithCString(std::ptr::null_mut(), cs.as_ptr(), UTF8_ENCODING) };
                    let val = unsafe { CFDictionaryGetValue(bounds, s as *const c_void) };
                    unsafe { CFRelease(s) };
                    val
                }).unwrap_or(std::ptr::null_mut())
            };
            (
                cf_number_f64(key("X")).unwrap_or(0.0) as i32,
                cf_number_f64(key("Y")).unwrap_or(0.0) as i32,
                cf_number_f64(key("Width")).unwrap_or(0.0) as i32,
                cf_number_f64(key("Height")).unwrap_or(0.0) as i32,
            )
        } else {
            (0, 0, 0, 0)
        };
        let title = cf_string(unsafe { CFDictionaryGetValue(dict, kCGWindowName) });
        let owner = cf_string(unsafe { CFDictionaryGetValue(dict, kCGWindowOwnerName) });
        let pid = cf_number_i32(unsafe { CFDictionaryGetValue(dict, kCGWindowOwnerPID) }).unwrap_or(0) as u32;
        if w > 0 && h > 0 {
            out.push(WindowInfo { id: wid, x, y, width: w, height: h, title, pid, process: owner });
        }
    }
    unsafe { CFRelease(arr) };
    out
}

pub(crate) fn capture_rect(x: c_int, y: c_int, w: c_int, h: c_int) -> Option<CaptureFrame> {
    if w <= 0 || h <= 0 { return None; }
    let rect = CGRect {
        origin: CGPoint { x: x as f64, y: y as f64 },
        size: CGSize { width: w as f64, height: h as f64 },
    };
    let img = unsafe {
        CGWindowListCreateImage(rect, K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY, 0, K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING)
    };
    let frame = cgimage_to_frame(img);
    if !img.is_null() { unsafe { CFRelease(img) }; }
    frame
}

pub(crate) fn capture_window(window_id: u64) -> Option<CaptureFrame> {
    let img = unsafe {
        CGWindowListCreateImage(CGRect::null(), 1 << 1, window_id as u32, K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING)
    };
    let frame = cgimage_to_frame(img);
    if !img.is_null() { unsafe { CFRelease(img) }; }
    frame
}

impl CGRect {
    fn null() -> Self {
        Self { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 0.0, height: 0.0 } }
    }
}
