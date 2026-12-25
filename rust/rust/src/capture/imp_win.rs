//! Windows 实现：GDI BitBlt（桌面）+ PrintWindow（指定窗口）+ EnumWindows / EnumDisplayMonitors。
//!
//! 手写 Win32 FFI，不引入 windows crate（避免静态库体积膨胀）；
//! 与 GNU/Msvc 目标均兼容（LONG=i32, DWORD=u32, HANDLE=*mut c_void）。

use std::ffi::{c_char, c_int, c_ulong, c_void, CString};

use super::{CaptureFrame, ScreenInfo, WindowInfo};

#[link(name = "user32")]
extern "system" {
    fn GetDesktopWindow() -> *mut c_void;
    fn GetDC(hwnd: *mut c_void) -> *mut c_void;
    fn ReleaseDC(hwnd: *mut c_void, dc: *mut c_void) -> c_int;
    fn GetWindowRect(hwnd: *mut c_void, rect: *mut RECT) -> c_int;
    fn GetClientRect(hwnd: *mut c_void, rect: *mut RECT) -> c_int;
    fn ClientToScreen(hwnd: *mut c_void, pt: *mut POINT) -> c_int;
    fn IsWindowVisible(hwnd: *mut c_void) -> c_int;
    fn GetWindowTextLengthW(hwnd: *mut c_void) -> c_int;
    fn GetWindowTextW(hwnd: *mut c_void, buf: *mut u16, max: c_int) -> c_int;
    fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    fn EnumWindows(cb: Option<extern "system" fn(*mut c_void, usize) -> c_int>, lparam: usize) -> c_int;
    fn GetSystemMetrics(index: c_int) -> c_int;
    fn EnumDisplayMonitors(
        dc: *mut c_void,
        clip: *mut RECT,
        cb: Option<extern "system" fn(*mut c_void, *mut c_void, *mut RECT, usize) -> c_int>,
        lparam: usize,
    ) -> c_int;
    fn GetMonitorInfoW(monitor: *mut c_void, info: *mut MONITORINFO) -> c_int;
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(dc: *mut c_void) -> *mut c_void;
    fn CreateCompatibleBitmap(dc: *mut c_void, w: c_int, h: c_int) -> *mut c_void;
    fn SelectObject(dc: *mut c_void, obj: *mut c_void) -> *mut c_void;
    fn BitBlt(
        dst: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int,
        src: *mut c_void, sx: c_int, sy: c_int, rop: u32,
    ) -> c_int;
    fn PrintWindow(hwnd: *mut c_void, dc: *mut c_void, flags: u32) -> c_int;
    fn GetDIBits(
        dc: *mut c_void, bitmap: *mut c_void, start: u32, count: u32,
        bits: *mut c_void, info: *mut BITMAPINFO, usage: u32,
    ) -> c_int;
    fn DeleteObject(obj: *mut c_void) -> c_int;
    fn DeleteDC(dc: *mut c_void) -> c_int;
}

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: c_int, pid: u32) -> *mut c_void;
    fn QueryFullProcessImageNameW(
        proc_: *mut c_void, flags: u32, path: *mut u16, size: *mut u32,
    ) -> c_int;
    fn CloseHandle(h: *mut c_void) -> c_int;
}

#[repr(C)]
struct RECT { left: i32, top: i32, right: i32, bottom: i32 }
#[repr(C)]
struct POINT { x: i32, y: i32 }
#[repr(C)]
struct MONITORINFO {
    cb_size: u32,
    rc_monitor: RECT,
    rc_work: RECT,
    flags: u32,
}
#[repr(C)]
struct BITMAPINFOHEADER {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}
#[repr(C)]
struct BITMAPINFO { header: BITMAPINFOHEADER, colors: [u32; 1] }

const SRCCOPY: u32 = 0x00CC_0020;
const CAPTUREBLT: u32 = 0x4000_0000;
const PW_RENDERFULLCONTENT: u32 = 2;
const DIB_RGB_COLORS: u32 = 0;
const SM_XVIRTUALSCREEN: c_int = 76;
const SM_YVIRTUALSCREEN: c_int = 77;
const SM_CXVIRTUALSCREEN: c_int = 78;
const SM_CYVIRTUALSCREEN: c_int = 79;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

/// 把 BGRA（自顶向下）转为 RGBA8。
fn bgra_to_rgba(bgra: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut rgba = vec![0u8; w * h * 4];
    for i in 0..(w * h) {
        rgba[i * 4] = bgra[i * 4 + 2];
        rgba[i * 4 + 1] = bgra[i * 4 + 1];
        rgba[i * 4 + 2] = bgra[i * 4];
        rgba[i * 4 + 3] = 255;
    }
    rgba
}

/// 从 GDI 内存 DC 读取 32bpp 自顶向下 DIB 并转成 RGBA。
fn dib_to_frame(dc: *mut c_void, bitmap: *mut c_void, w: c_int, h: c_int) -> Option<CaptureFrame> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let w = w as usize;
    let h = h as usize;
    let mut info = BITMAPINFO {
        header: BITMAPINFOHEADER {
            bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            bi_width: w as i32,
            bi_height: -(h as i32), // 负高 = 自顶向下
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0, // BI_RGB
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        colors: [0],
    };
    let mut bgra = vec![0u8; w * h * 4];
    let got = unsafe {
        GetDIBits(
            dc, bitmap, 0, h as u32,
            bgra.as_mut_ptr() as *mut c_void,
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if got == 0 {
        return None;
    }
    Some(CaptureFrame { width: w, height: h, rgba: bgra_to_rgba(&bgra, w, h) })
}

fn grab_dc(src: *mut c_void, x: c_int, y: c_int, w: c_int, h: c_int, use_print: bool, hwnd: *mut c_void) -> Option<CaptureFrame> {
    let mem = unsafe { CreateCompatibleDC(src) };
    if mem.is_null() {
        return None;
    }
    let bmp = unsafe { CreateCompatibleBitmap(src, w, h) };
    if bmp.is_null() {
        unsafe { DeleteDC(mem) };
        return None;
    }
    let old = unsafe { SelectObject(mem, bmp) };
    let ok = if use_print {
        unsafe { PrintWindow(hwnd, mem, PW_RENDERFULLCONTENT) }
    } else {
        unsafe { BitBlt(mem, 0, 0, w, h, src, x, y, SRCCOPY | CAPTUREBLT) }
    };
    let frame = if ok != 0 { dib_to_frame(mem, bmp, w, h) } else { None };
    unsafe {
        SelectObject(mem, old);
        DeleteObject(bmp);
        DeleteDC(mem);
    }
    frame
}

extern "system" fn enum_monitor_cb(
    monitor: *mut c_void,
    _dc: *mut c_void,
    _clip: *mut RECT,
    lparam: usize,
) -> c_int {
    let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
    info.cb_size = std::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
        let out = unsafe { &mut *(lparam as *mut Vec<ScreenInfo>) };
        let r = info.rc_monitor;
        out.push(ScreenInfo {
            name: format!("Monitor-{}", out.len()),
            x: r.left,
            y: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
            scale_factor: 1.0,
            primary: (info.flags & 1) != 0, // MONITORINFOF_PRIMARY
        });
    }
    1
}

pub(crate) fn screens() -> Vec<ScreenInfo> {
    let mut out = Vec::new();
    unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null_mut(), Some(enum_monitor_cb), &mut out as *mut _ as usize) };
    if out.is_empty() {
        let x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
        let h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
        if w > 0 && h > 0 {
            out.push(ScreenInfo { name: "Primary".into(), x, y, width: w, height: h, scale_factor: 1.0, primary: true });
        }
    }
    out
}

fn process_name(pid: u32) -> String {
    if pid == 0 { return String::new(); }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() { return String::new(); }
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) };
    unsafe { CloseHandle(h) };
    if ok == 0 { return String::new(); }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    full.rsplit(['\\', '/']).next().unwrap_or("").to_string()
}

extern "system" fn enum_window_cb(hwnd: *mut c_void, lparam: usize) -> c_int {
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1;
    }
    let mut r: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(hwnd, &mut r) };
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    if w <= 0 || h <= 0 {
        return 1;
    }
    let tlen = unsafe { GetWindowTextLengthW(hwnd) };
    let mut title = String::new();
    if tlen > 0 {
        let mut buf = vec![0u16; (tlen + 1) as usize];
        let got = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as c_int) };
        if got > 0 {
            title = String::from_utf16_lossy(&buf[..got as usize]);
        }
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    let out = unsafe { &mut *(lparam as *mut Vec<WindowInfo>) };
    out.push(WindowInfo {
        id: hwnd as u64,
        x: r.left,
        y: r.top,
        width: w,
        height: h,
        title,
        pid,
        process: process_name(pid),
    });
    1
}

pub(crate) fn windows() -> Vec<WindowInfo> {
    let mut out = Vec::new();
    unsafe { EnumWindows(Some(enum_window_cb), &mut out as *mut _ as usize) };
    out
}

pub(crate) fn capture_rect(x: c_int, y: c_int, w: c_int, h: c_int) -> Option<CaptureFrame> {
    if w <= 0 || h <= 0 { return None; }
    let desktop = unsafe { GetDesktopWindow() };
    let dc = unsafe { GetDC(desktop) };
    if dc.is_null() { return None; }
    let frame = grab_dc(dc, x, y, w, h, false, std::ptr::null_mut());
    unsafe { ReleaseDC(desktop, dc) };
    frame
}

pub(crate) fn capture_window(window_id: u64) -> Option<CaptureFrame> {
    let hwnd = window_id as *mut c_void;
    let mut r: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut r) } == 0 { return None; }
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let dc = unsafe { GetDC(std::ptr::null_mut()) };
    if dc.is_null() { return None; }
    // 优先 PrintWindow（能抓被遮挡/DWM 离屏内容），失败回退屏幕区域 BitBlt。
    let frame = grab_dc(dc, r.left, r.top, w, h, true, hwnd)
        .or_else(|| grab_dc(dc, r.left, r.top, w, h, false, std::ptr::null_mut()));
    unsafe { ReleaseDC(std::ptr::null_mut(), dc) };
    frame
}

#[allow(dead_code)]
fn _unused(_: c_ulong, _: CString) {}
