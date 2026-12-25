//! Linux X11 实现：桌面/窗口抓屏 + 显示器与顶层窗口枚举。
//!
//! 只依赖 libX11（x11 crate 为纯 FFI 声明），在 headless Xvfb 下也可真实抓屏，
//! 便于沙箱自动化验证（帧像素 / 窗口矩形 / 取色）。

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_uchar, c_uint, c_ulong, c_void, CStr};
use std::fs;

use x11::xlib::*;

use super::{CaptureFrame, ScreenInfo, WindowInfo};

// x11 crate 的 x11_link! 宏只生成 extern 声明、不携带 #[link(name="X11")]，
// 这里显式声明本机库，确保 rustc 与 cgo 链接期都带上 -lX11。
#[link(name = "X11")]
extern "C" {}

const Z_PIXMAP: c_int = 2;
const IS_VIEWABLE: c_int = 2;
const PROP_MODE_REPLACE: c_int = 0;
const ANY_PROPERTY_TYPE: c_ulong = 0;

// Xlib Display 非 Send，用线程局部缓存连接：避免每次抓屏 open/close 的开销。
// 进程退出时由 OS 回收连接；Xlib 单线程使用不触发并发问题（抓屏都在调用线程）。
thread_local! {
    static DISPLAY: RefCell<Option<*mut Display>> = const { RefCell::new(None) };
}

fn display() -> Option<*mut Display> {
    DISPLAY.with(|cell| {
        let mut slot = cell.borrow_mut();
        if let Some(d) = *slot {
            return Some(d);
        }
        let d = unsafe { XOpenDisplay(std::ptr::null()) };
        if d.is_null() {
            None
        } else {
            *slot = Some(d);
            Some(d)
        }
    })
}

/// 读取窗口属性（_NET_WM_NAME 等）；req_type 为 0 表示任意类型。
fn read_prop(d: *mut Display, w: c_ulong, atom: c_ulong, req_type: c_ulong) -> Option<(Vec<u8>, c_int)> {
    if atom == 0 {
        return None; // 属性不存在（XInternAtom only_if_exists=1 返回 0），避免 BadAtom 致命错误
    }
    let mut actual_type: c_ulong = 0;
    let mut actual_format: c_int = 0;
    let mut nitems: c_ulong = 0;
    let mut bytes_after: c_ulong = 0;
    let mut prop: *mut c_uchar = std::ptr::null_mut();
    let ok = unsafe {
        XGetWindowProperty(
            d, w, atom, 0, 4096, 0, req_type,
            &mut actual_type, &mut actual_format, &mut nitems, &mut bytes_after, &mut prop,
        )
    };
    if ok != 0 || prop.is_null() || nitems == 0 {
        if !prop.is_null() {
            unsafe { XFree(prop as *mut c_void) };
        }
        return None;
    }
    let bytes = unsafe { std::slice::from_raw_parts(prop, nitems as usize) }.to_vec();
    let fmt = actual_format;
    unsafe { XFree(prop as *mut c_void) };
    Some((bytes, fmt))
}

fn read_name(d: *mut Display, w: c_ulong, prop_atom: c_ulong, as_utf8: bool) -> Option<String> {
    let req_type = if as_utf8 { atom(d, c"UTF8_STRING") } else { ANY_PROPERTY_TYPE };
    let (bytes, _) = read_prop(d, w, prop_atom, req_type)?;
    let s = String::from_utf8_lossy(&bytes).trim_matches('\0').to_string();
    if s.is_empty() { None } else { Some(s) }
}

fn atom(d: *mut Display, name: &CStr) -> c_ulong {
    unsafe { XInternAtom(d, name.as_ptr(), 1) }
}

fn pid_comm(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    fs::read_to_string(format!("/proc/{}/comm", pid))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// 枚举显示器：优先 Xinerama（现代 X11 多屏通常是一个 Screen + 多 Monitor），
/// 否则回退到 XScreenCount 逐 Screen 枚举。
pub(crate) fn screens() -> Vec<ScreenInfo> {
    let d = match display() {
        Some(d) => d,
        None => return Vec::new(),
    };
    let root = unsafe { XDefaultRootWindow(d) };
    let xinerama = atom(d, c"_XINERAMA_SIG");
    let info_atom = atom(d, c"_XINERAMA_SCREENINFO");

    if xinerama != 0 && info_atom != 0 {
        let mut actual_type = 0;
        let mut actual_format = 0;
        let mut nitems = 0;
        let mut bytes_after = 0;
        let mut prop: *mut c_uchar = std::ptr::null_mut();
        let ok = unsafe {
            XGetWindowProperty(
                d, root, info_atom, 0, 4096, 0, ANY_PROPERTY_TYPE,
                &mut actual_type, &mut actual_format, &mut nitems, &mut bytes_after, &mut prop,
            )
        };
        if ok == 0 && !prop.is_null() && actual_format == 32 && nitems >= 4 {
            // 每个 XineramaScreenInfo: short x, y, width, height (8 bytes)
            let bytes = unsafe { std::slice::from_raw_parts(prop, (nitems as usize) * 4) };
            let mut out = Vec::new();
            for chunk in bytes.chunks_exact(8) {
                let x = i16::from_ne_bytes([chunk[0], chunk[1]]) as i32;
                let y = i16::from_ne_bytes([chunk[2], chunk[3]]) as i32;
                let w = i16::from_ne_bytes([chunk[4], chunk[5]]) as i32;
                let h = i16::from_ne_bytes([chunk[6], chunk[7]]) as i32;
                if w > 0 && h > 0 {
                    out.push(ScreenInfo {
                        name: format!("Xinerama-{}", out.len()),
                        x, y, width: w, height: h,
                        scale_factor: 1.0,
                        primary: out.is_empty(),
                    });
                }
            }
            unsafe { XFree(prop as *mut c_void) };
            if !out.is_empty() {
                return out;
            }
        }
        if !prop.is_null() {
            unsafe { XFree(prop as *mut c_void) };
        }
    }

    let count = unsafe { XScreenCount(d) };
    let mut out = Vec::new();
    for i in 0..count {
        let screen = unsafe { XScreenOfDisplay(d, i) };
        if screen.is_null() {
            continue;
        }
        let w = unsafe { XWidthOfScreen(screen) };
        let h = unsafe { XHeightOfScreen(screen) };
        if w > 0 && h > 0 {
            out.push(ScreenInfo {
                name: format!("X11-Screen-{}", i),
                x: 0,
                y: 0,
                width: w,
                height: h,
                scale_factor: 1.0,
                primary: i == 0,
            });
        }
    }
    out
}

/// 递归收集可映射的顶层/子窗口（用于窗口枚举）。
fn collect_windows(d: *mut Display, root: c_ulong, out: &mut Vec<WindowInfo>, depth: usize) {
    if depth > 4 {
        return;
    }
    let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
    if unsafe { XGetWindowAttributes(d, root, &mut attrs) } == 0 {
        return;
    }
    if attrs.map_state == IS_VIEWABLE && attrs.width > 0 && attrs.height > 0 {
        let net_name = atom(d, c"_NET_WM_NAME");
        let title = read_name(d, root, net_name, true)
            .or_else(|| read_name(d, root, net_name, false))
            .or_else(|| {
                let mut name: *mut c_char = std::ptr::null_mut();
                if unsafe { XFetchName(d, root, &mut name) } != 0 && !name.is_null() {
                    let s = unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned();
                    unsafe { XFree(name as *mut c_void) };
                    Some(s)
                } else {
                    if !name.is_null() {
                        unsafe { XFree(name as *mut c_void) };
                    }
                    None
                }
            })
            .unwrap_or_default();
        let pid_atom = atom(d, c"_NET_WM_PID");
        let mut pid = 0u32;
        if pid_atom != 0 {
            let mut actual_type = 0;
            let mut actual_format = 0;
            let mut nitems = 0;
            let mut bytes_after = 0;
            let mut prop: *mut c_uchar = std::ptr::null_mut();
            if unsafe {
                XGetWindowProperty(
                    d, root, pid_atom, 0, 1, 0, ANY_PROPERTY_TYPE,
                    &mut actual_type, &mut actual_format, &mut nitems, &mut bytes_after, &mut prop,
                )
            } == 0 && !prop.is_null() && nitems >= 1
            {
                pid = unsafe { *(prop as *const u32) };
                unsafe { XFree(prop as *mut c_void) };
            } else if !prop.is_null() {
                unsafe { XFree(prop as *mut c_void) };
            }
        }
        // 把绝对坐标换算到根窗口坐标系
        let mut child: c_ulong = 0;
        let mut parent: c_ulong = 0;
        let mut x = attrs.x;
        let mut y = attrs.y;
        unsafe { XTranslateCoordinates(d, root, attrs.root, 0, 0, &mut x, &mut y, &mut child) };
        let _ = parent;
        out.push(WindowInfo {
            id: root as u64,
            x,
            y,
            width: attrs.width,
            height: attrs.height,
            title,
            pid,
            process: pid_comm(pid),
        });
    }

    let mut root_ret = 0;
    let mut parent_ret = 0;
    let mut children: *mut c_ulong = std::ptr::null_mut();
    let mut nchildren: c_uint = 0;
    if unsafe { XQueryTree(d, root, &mut root_ret, &mut parent_ret, &mut children, &mut nchildren) } == 0
        || children.is_null()
    {
        return;
    }
    let ids = unsafe { std::slice::from_raw_parts(children, nchildren as usize) }.to_vec();
    unsafe { XFree(children as *mut c_void) };
    for id in ids {
        collect_windows(d, id, out, depth + 1);
    }
}

pub(crate) fn windows() -> Vec<WindowInfo> {
    let d = match display() {
        Some(d) => d,
        None => return Vec::new(),
    };
    let root = unsafe { XDefaultRootWindow(d) };
    let mut out = Vec::new();
    collect_windows(d, root, &mut out, 0);
    out
}

/// 把 XImage（ZPixmap）转换为自顶向下 RGBA8。
/// 按 bytes_per_line 步进、按颜色掩码提取通道，兼容 24/32bpp 与不同字节序。
fn ximage_to_rgba(img: *mut XImage) -> Option<CaptureFrame> {
    if img.is_null() {
        return None;
    }
    unsafe {
        let w = (*img).width as usize;
        let h = (*img).height as usize;
        let bpp = (*img).bits_per_pixel;
        let stride = (*img).bytes_per_line as usize;
        let data = (*img).data as *const u8;
        if w == 0 || h == 0 || bpp < 8 || stride == 0 || data.is_null() {
            XDestroyImage(img);
            return None;
        }
        let mut rgba = vec![0u8; w * h * 4];
        let rm = (*img).red_mask;
        let gm = (*img).green_mask;
        let bm = (*img).blue_mask;
        let lsb = (*img).byte_order == 0; // LSBFirst
        let bytes_pp = (bpp / 8) as usize;
        for y in 0..h {
            let row = data.add(y * stride);
            for x in 0..w {
                let mut pixel: u64 = 0;
                for b in 0..bytes_pp {
                    let byte = *row.add(x * bytes_pp + b) as u64;
                    pixel |= byte << (if lsb { b * 8 } else { (bytes_pp - 1 - b) * 8 });
                }
                let extract = |mask: u64| -> u8 {
                    if mask == 0 {
                        return 0;
                    }
                    let mut shift = 0;
                    while (mask >> shift) & 1 == 0 {
                        shift += 1;
                    }
                    let bits = (mask >> shift).count_ones();
                    let val = (pixel & mask) >> shift;
                    if bits >= 8 {
                        (val >> (bits - 8)) as u8
                    } else {
                        ((val * 255) / ((1u64 << bits) - 1)) as u8
                    }
                };
                let o = (y * w + x) * 4;
                rgba[o] = extract(rm);
                rgba[o + 1] = extract(gm);
                rgba[o + 2] = extract(bm);
                rgba[o + 3] = 255;
            }
        }
        XDestroyImage(img);
        Some(CaptureFrame { width: w, height: h, rgba })
    }
}

fn grab(d: *mut Display, drawable: c_ulong, x: c_int, y: c_int, w: c_int, h: c_int) -> Option<CaptureFrame> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let img = unsafe {
        XGetImage(d, drawable, x, y, w as c_uint, h as c_uint, !0, Z_PIXMAP)
    };
    ximage_to_rgba(img)
}

pub(crate) fn capture_rect(x: c_int, y: c_int, w: c_int, h: c_int) -> Option<CaptureFrame> {
    let d = display()?;
    let root = unsafe { XDefaultRootWindow(d) };
    grab(d, root, x, y, w, h)
}

pub(crate) fn capture_window(window_id: u64) -> Option<CaptureFrame> {
    let d = display()?;
    let w = window_id as c_ulong;
    let mut attrs: XWindowAttributes = unsafe { std::mem::zeroed() };
    if unsafe { XGetWindowAttributes(d, w, &mut attrs) } == 0 {
        return None;
    }
    grab(d, w, 0, 0, attrs.width, attrs.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ximage_channel_extraction() {
        // 用纯掩码逻辑验证 32bpp ARGB 常见掩码的通道提取
        let extract = |pixel: u64, mask: u64| -> u8 {
            let mut shift = 0;
            while (mask >> shift) & 1 == 0 { shift += 1; }
            let bits = (mask >> shift).count_ones();
            let val = (pixel & mask) >> shift;
            if bits >= 8 { (val >> (bits - 8)) as u8 }
            else { ((val * 255) / ((1u64 << bits) - 1)) as u8 }
        };
        let px = 0x00ff_8040u64; // R=0xff G=0x80 B=0x40
        assert_eq!(extract(px, 0x00ff0000), 0xff);
        assert_eq!(extract(px, 0x0000ff00), 0x80);
        assert_eq!(extract(px, 0x000000ff), 0x40);
    }
}
