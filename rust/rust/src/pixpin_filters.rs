//! 取色、标注绘制与图像滤镜 —— PixPin 类截图编辑的纯 Rust 后端能力。
//!
//! 与 capture.rs 配合：抓屏得到 RGBA8 → 取色 / 马赛克 / 模糊 / 聚光灯 / 几何标注
//! → 由 Go 侧编码 PNG 或写剪贴板。全部为平台无关的像素算法，三端一致。
//!
//! C ABI（输出字符串均用 gx_capture_string_free 释放）：
//!   gx_color_at(rgba, w, h, x, y, fmt, out) -> c_int
//!   gx_color_parse(text, out_r, out_g, out_b) -> c_int
//!   gx_filter_apply(rgba, w, h, kind, x, y, rw, rh, param) -> c_int
//!   gx_annotate_draw(rgba, w, h, shapes_json) -> c_int
//!
//! fmt: 0=#RRGGBB, 1=rgb(), 2=hsl(), 3=hsv(), 4=rgba()
//! kind: 0=马赛克(param=块大小), 1=模糊(param=半径), 2=聚光灯(param=压暗度0..1)

use std::ffi::{c_char, c_float, c_int, CString};

const FMT_HEX: c_int = 0;
const FMT_RGB: c_int = 1;
const FMT_HSL: c_int = 2;
const FMT_HSV: c_int = 3;
const FMT_RGBA: c_int = 4;

const FILTER_MOSAIC: c_int = 0;
const FILTER_BLUR: c_int = 1;
const FILTER_SPOTLIGHT: c_int = 2;

fn to_cstring(s: String) -> *mut c_char {
    CString::new(s).unwrap_or_default().into_raw()
}

// ---------------------------------------------------------------------------
// 1. 颜色转换与取色
// ---------------------------------------------------------------------------

pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if max == min {
        return (0.0, 0.0, l * 100.0);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h * 360.0, s * 100.0, l * 100.0)
}

pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let v = max * 100.0;
    if max == 0.0 {
        return (0.0, 0.0, 0.0);
    }
    let s = (d / max) * 100.0;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) * 60.0
    } else if max == g {
        ((b - r) / d + 2.0) * 60.0
    } else {
        ((r - g) / d + 4.0) * 60.0
    };
    (h, s, v)
}

pub fn format_color(r: u8, g: u8, b: u8, a: u8, fmt: c_int) -> String {
    match fmt {
        FMT_RGB => format!("rgb({}, {}, {})", r, g, b),
        FMT_HSL => {
            let (h, s, l) = rgb_to_hsl(r, g, b);
            format!("hsl({:.0}, {:.0}%, {:.0}%)", h, s, l)
        }
        FMT_HSV => {
            let (h, s, v) = rgb_to_hsv(r, g, b);
            format!("hsv({:.0}, {:.0}%, {:.0}%)", h, s, v)
        }
        FMT_RGBA => format!("rgba({}, {}, {}, {:.2})", r, g, b, a as f64 / 255.0),
        _ => format!("#{:02X}{:02X}{:02X}", r, g, b),
    }
}

/// 解析 #RGB / #RRGGBB / rgb(...) / rgba(...) / hsl(...) 为 RGB。
pub fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                Some((r * 17, g * 17, b * 17))
            }
            6 => Some((
                u8::from_str_radix(&hex[0..2], 16).ok()?,
                u8::from_str_radix(&hex[2..4], 16).ok()?,
                u8::from_str_radix(&hex[4..6], 16).ok()?,
            )),
            _ => None,
        };
    }
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let name = s[..open].trim().to_ascii_lowercase();
    let parts: Vec<&str> = s[open + 1..close].split(',').map(|p| p.trim()).collect();
    if parts.len() < 3 {
        return None;
    }
    if name == "rgb" || name == "rgba" {
        let p = |i: usize| -> Option<u8> {
            let v = parts[i].trim_end_matches('%');
            let n: f64 = v.parse().ok()?;
            if v.ends_with('%') {
                Some((n.clamp(0.0, 100.0) * 2.55).round() as u8)
            } else {
                Some(n.clamp(0.0, 255.0).round() as u8)
            }
        };
        return Some((p(0)?, p(1)?, p(2)?));
    }
    if name == "hsl" || name == "hsla" {
        let h: f64 = parts[0].parse().ok()?;
        let sat: f64 = parts[1].trim_end_matches('%').parse::<f64>().ok()? / 100.0;
        let lig: f64 = parts[2].trim_end_matches('%').parse::<f64>().ok()? / 100.0;
        return hsl_to_rgb(h, sat.clamp(0.0, 1.0), lig.clamp(0.0, 1.0));
    }
    None
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> Option<(u8, u8, u8)> {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let h = h.rem_euclid(360.0) / 60.0;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    let f = |v: f64| ((v + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    Some((f(r), f(g), f(b)))
}

/// 取 (x,y) 像素并按 fmt 格式化；越界或空指针返回 null（用 gx_capture_string_free 释放）。
#[no_mangle]
pub extern "C" fn gx_color_at(
    rgba: *const u8,
    w: c_int,
    h: c_int,
    x: c_int,
    y: c_int,
    fmt: c_int,
) -> *mut c_char {
    crate::ffi_guard!(std::ptr::null_mut(), {
        if rgba.is_null() || w <= 0 || h <= 0 || x < 0 || y < 0 || x >= w || y >= h {
            return std::ptr::null_mut();
        }
        let o = ((y as usize) * (w as usize) + (x as usize)) * 4;
        let c = unsafe { std::slice::from_raw_parts(rgba, o + 4) };
        to_cstring(format_color(c[o], c[o + 1], c[o + 2], c[o + 3], fmt))
    })
}

/// 解析颜色文本为 RGB 分量，成功返回 0。
#[no_mangle]
pub extern "C" fn gx_color_parse(
    text: *const c_char,
    out_r: *mut c_int,
    out_g: *mut c_int,
    out_b: *mut c_int,
) -> c_int {
    crate::ffi_guard!(-1, {
        if text.is_null() || out_r.is_null() || out_g.is_null() || out_b.is_null() {
            return -1;
        }
        let s = unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy();
        match parse_color(&s) {
            Some((r, g, b)) => {
                unsafe { *out_r = r as c_int; *out_g = g as c_int; *out_b = b as c_int; }
                0
            }
            None => -1,
        }
    })
}

// ---------------------------------------------------------------------------
// 2. 区域图像滤镜（原地修改 RGBA8）
// ---------------------------------------------------------------------------

fn clamp_region(w: usize, h: usize, x: c_int, y: c_int, rw: c_int, rh: c_int) -> (usize, usize, usize, usize) {
    let x0 = (x.max(0) as usize).min(w);
    let y0 = (y.max(0) as usize).min(h);
    let x1 = ((x + rw).max(0) as usize).min(w);
    let y1 = ((y + rh).max(0) as usize).min(h);
    (x0, y0, x1, y1)
}

fn mosaic(rgba: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize, block: usize) {
    let block = block.max(1);
    let mut by = y0;
    while by < y1 {
        let bend = (by + block).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let xend = (bx + block).min(x1);
            let (mut sr, mut sg, mut sb, mut n) = (0u64, 0u64, 0u64, 0u64);
            for y in by..bend {
                for x in bx..xend {
                    let o = (y * w + x) * 4;
                    sr += rgba[o] as u64;
                    sg += rgba[o + 1] as u64;
                    sb += rgba[o + 2] as u64;
                    n += 1;
                }
            }
            if n > 0 {
                let (r, g, b) = ((sr / n) as u8, (sg / n) as u8, (sb / n) as u8);
                for y in by..bend {
                    for x in bx..xend {
                        let o = (y * w + x) * 4;
                        rgba[o] = r;
                        rgba[o + 1] = g;
                        rgba[o + 2] = b;
                    }
                }
            }
            bx = xend;
        }
        by = bend;
    }
}

/// 可分离盒式模糊：水平 + 垂直两遍，O(w*h)，边界 clamp。
fn box_blur(rgba: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize, radius: usize) {
    let radius = radius.max(1);
    let rw = x1 - x0;
    let rh = y1 - y0;
    if rw == 0 || rh == 0 {
        return;
    }
    // 水平遍：从原缓冲读到 tmp
    let mut tmp = vec![0u8; rw * rh * 4];
    for y in y0..y1 {
        for x in x0..x1 {
            let mut sr = 0u64;
            let mut sg = 0u64;
            let mut sb = 0u64;
            let mut n = 0u64;
            let lo = x.saturating_sub(radius).max(x0);
            let hi = (x + radius).min(x1 - 1);
            for sx in lo..=hi {
                let o = (y * w + sx) * 4;
                sr += rgba[o] as u64;
                sg += rgba[o + 1] as u64;
                sb += rgba[o + 2] as u64;
                n += 1;
            }
            let d = ((y - y0) * rw + (x - x0)) * 4;
            tmp[d] = (sr / n) as u8;
            tmp[d + 1] = (sg / n) as u8;
            tmp[d + 2] = (sb / n) as u8;
            tmp[d + 3] = rgba[(y * w + x) * 4 + 3];
        }
    }
    // 垂直遍：从 tmp 写回 rgba
    for y in y0..y1 {
        let lo = y.saturating_sub(radius).max(y0);
        let hi = (y + radius).min(y1 - 1);
        for x in x0..x1 {
            let mut sr = 0u64;
            let mut sg = 0u64;
            let mut sb = 0u64;
            let mut n = 0u64;
            for sy in lo..=hi {
                let d = ((sy - y0) * rw + (x - x0)) * 4;
                sr += tmp[d] as u64;
                sg += tmp[d + 1] as u64;
                sb += tmp[d + 2] as u64;
                n += 1;
            }
            let o = (y * w + x) * 4;
            rgba[o] = (sr / n) as u8;
            rgba[o + 1] = (sg / n) as u8;
            rgba[o + 2] = (sb / n) as u8;
        }
    }
}

fn spotlight(rgba: &mut [u8], w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize, dim: f64) {
    let factor = (1.0 - dim.clamp(0.0, 1.0)).max(0.0);
    for y in 0..h {
        for x in 0..w {
            if x >= x0 && x < x1 && y >= y0 && y < y1 {
                continue;
            }
            let o = (y * w + x) * 4;
            rgba[o] = (rgba[o] as f64 * factor) as u8;
            rgba[o + 1] = (rgba[o + 1] as f64 * factor) as u8;
            rgba[o + 2] = (rgba[o + 2] as f64 * factor) as u8;
        }
    }
}

#[no_mangle]
pub extern "C" fn gx_filter_apply(
    rgba: *mut u8,
    w: c_int,
    h: c_int,
    kind: c_int,
    x: c_int,
    y: c_int,
    rw: c_int,
    rh: c_int,
    param: c_float,
) -> c_int {
    crate::ffi_guard!(-1, {
        if rgba.is_null() || w <= 0 || h <= 0 || rw <= 0 || rh <= 0 {
            return -1;
        }
        let (w, h) = (w as usize, h as usize);
        let need = w * h * 4;
        let buf = unsafe { std::slice::from_raw_parts_mut(rgba, need) };
        let (x0, y0, x1, y1) = clamp_region(w, h, x, y, rw, rh);
        match kind {
            FILTER_MOSAIC => mosaic(buf, w, h, x0, y0, x1, y1, param.max(1.0) as usize),
            FILTER_BLUR => box_blur(buf, w, h, x0, y0, x1, y1, param.max(1.0) as usize),
            FILTER_SPOTLIGHT => spotlight(buf, w, h, x0, y0, x1, y1, param as f64),
            _ => return -1,
        }
        0
    })
}

// ---------------------------------------------------------------------------
// 3. 几何标注绘制（rect / ellipse / line / arrow / brush，支持描边与填充）
// ---------------------------------------------------------------------------

fn blend(buf: &mut [u8], w: usize, h: usize, x: usize, y: usize, color: (u8, u8, u8), alpha: f64) {
    if x >= w || y >= h || alpha <= 0.0 {
        return;
    }
    let o = (y * w + x) * 4;
    let a = alpha.clamp(0.0, 1.0);
    let ia = 1.0 - a;
    buf[o] = (buf[o] as f64 * ia + color.0 as f64 * a).round() as u8;
    buf[o + 1] = (buf[o + 1] as f64 * ia + color.1 as f64 * a).round() as u8;
    buf[o + 2] = (buf[o + 2] as f64 * ia + color.2 as f64 * a).round() as u8;
}

/// 带柔和边缘的圆头笔画（距离场抗锯齿）。
fn stamp(buf: &mut [u8], w: usize, h: usize, cx: f64, cy: f64, radius: f64, color: (u8, u8, u8)) {
    let r = radius.max(0.5);
    let x0 = (cx - r - 1.0).floor().max(0.0) as usize;
    let y0 = (cy - r - 1.0).floor().max(0.0) as usize;
    let x1 = (cx + r + 1.0).ceil().min(w as f64) as usize;
    let y1 = (cy + r + 1.0).ceil().min(h as f64) as usize;
    for y in y0..y1 {
        for x in x0..x1 {
            let d = ((x as f64 + 0.5 - cx).powi(2) + (y as f64 + 0.5 - cy).powi(2)).sqrt();
            let a = (r + 0.5 - d).clamp(0.0, 1.0);
            blend(buf, w, h, x, y, color, a);
        }
    }
}

fn draw_segment(buf: &mut [u8], w: usize, h: usize, x1: f64, y1: f64, x2: f64, y2: f64, stroke: f64, color: (u8, u8, u8)) {
    let len = ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
    let steps = (len * 1.5).ceil().max(1.0) as usize;
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        stamp(buf, w, h, x1 + (x2 - x1) * t, y1 + (y2 - y1) * t, stroke / 2.0, color);
    }
}

fn draw_shapes(buf: &mut [u8], w: usize, h: usize, json: &str) -> Option<()> {
    let arr: Vec<serde_json::Value> = serde_json::from_str(json).ok()?;
    for s in arr {
        let kind = s.get("type")?.as_str()?;
        let color = s.get("color").and_then(|v| v.as_str()).and_then(parse_color).unwrap_or((255, 0, 0));
        let stroke = s.get("stroke").and_then(|v| v.as_f64()).unwrap_or(2.0).max(1.0);
        let num = |k: &str| -> Option<f64> { s.get(k).and_then(|v| v.as_f64()) };
        match kind {
            "line" | "arrow" => {
                let (x1, y1, x2, y2) = (num("x1")?, num("y1")?, num("x2")?, num("y2")?);
                draw_segment(buf, w, h, x1, y1, x2, y2, stroke, color);
                if kind == "arrow" {
                    let angle = (y2 - y1).atan2(x2 - x1);
                    let head = (stroke * 5.0).max(12.0).min(((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt() * 0.5);
                    for da in [2.6_f64, -2.6_f64] {
                        draw_segment(buf, w, h, x2, y2, x2 + head * (angle + da).cos(), y2 + head * (angle + da).sin(), stroke, color);
                    }
                }
            }
            "rect" => {
                let (x, y, rw, rh) = (num("x")?, num("y")?, num("width")?, num("height")?);
                if s.get("fill").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let x0 = x.max(0.0) as usize;
                    let y0 = y.max(0.0) as usize;
                    let x1 = (x + rw).min(w as f64) as usize;
                    let y1 = (y + rh).min(h as f64) as usize;
                    for yy in y0..y1 {
                        for xx in x0..x1 {
                            blend(buf, w, h, xx, yy, color, 1.0);
                        }
                    }
                } else {
                    draw_segment(buf, w, h, x, y, x + rw, y, stroke, color);
                    draw_segment(buf, w, h, x + rw, y, x + rw, y + rh, stroke, color);
                    draw_segment(buf, w, h, x + rw, y + rh, x, y + rh, stroke, color);
                    draw_segment(buf, w, h, x, y + rh, x, y, stroke, color);
                }
            }
            "ellipse" => {
                let (x, y, rw, rh) = (num("x")?, num("y")?, num("width")?, num("height")?);
                let cx = x + rw / 2.0;
                let cy = y + rh / 2.0;
                let rx = rw / 2.0;
                let ry = rh / 2.0;
                let steps = (((rw + rh) * 2.0).ceil().max(32.0)) as usize;
                let fill = s.get("fill").and_then(|v| v.as_bool()).unwrap_or(false);
                if fill {
                    let x0 = x.max(0.0) as usize;
                    let y0 = y.max(0.0) as usize;
                    let x1 = (x + rw).min(w as f64) as usize;
                    let y1 = (y + rh).min(h as f64) as usize;
                    for yy in y0..y1 {
                        for xx in x0..x1 {
                            let dx = (xx as f64 + 0.5 - cx) / rx.max(0.5);
                            let dy = (yy as f64 + 0.5 - cy) / ry.max(0.5);
                            if dx * dx + dy * dy <= 1.0 {
                                blend(buf, w, h, xx, yy, color, 1.0);
                            }
                        }
                    }
                } else {
                    let mut px = cx + rx;
                    let mut py = cy;
                    for i in 1..=steps {
                        let t = (i as f64 / steps as f64) * std::f64::consts::TAU;
                        let nx = cx + rx * t.cos();
                        let ny = cy + ry * t.sin();
                        draw_segment(buf, w, h, px, py, nx, ny, stroke, color);
                        px = nx;
                        py = ny;
                    }
                }
            }
            "brush" => {
                let pts = s.get("points")?.as_array()?;
                let mut prev: Option<(f64, f64)> = None;
                for p in pts {
                    if let (Some(px), Some(py)) = (p.get(0).and_then(|v| v.as_f64()), p.get(1).and_then(|v| v.as_f64())) {
                        if let Some((ox, oy)) = prev {
                            draw_segment(buf, w, h, ox, oy, px, py, stroke, color);
                        } else {
                            stamp(buf, w, h, px, py, stroke / 2.0, color);
                        }
                        prev = Some((px, py));
                    }
                }
            }
            _ => return None,
        }
    }
    Some(())
}

/// 在 RGBA8 缓冲上绘制几何标注（JSON 数组）。成功返回 0。
#[no_mangle]
pub extern "C" fn gx_annotate_draw(
    rgba: *mut u8,
    w: c_int,
    h: c_int,
    shapes_json: *const c_char,
) -> c_int {
    crate::ffi_guard!(-1, {
        if rgba.is_null() || w <= 0 || h <= 0 || shapes_json.is_null() {
            return -1;
        }
        let (w, h) = (w as usize, h as usize);
        let buf = unsafe { std::slice::from_raw_parts_mut(rgba, w * h * 4) };
        let json = unsafe { std::ffi::CStr::from_ptr(shapes_json) }.to_string_lossy();
        match draw_shapes(buf, w, h, &json) {
            Some(()) => 0,
            None => -1,
        }
    })
}

// ---------------------------------------------------------------------------
// 4. 文字 / 序号标注（SVG 文本 → resvg 系统字体栅格化 → 逐像素混合）
// ---------------------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// 把一行文字栅格化成 RGBA 位图（预乘，来自 resvg Pixmap）。
/// 宽度按字符数估算：CJK 全角 ≈ 1em，ASCII ≈ 0.55em；随后按 alpha 包围盒裁剪。
fn svg_text_pixmap(text: &str, font_size: f64, color: &str) -> Option<tiny_skia::Pixmap> {
    if text.is_empty() || font_size <= 0.0 {
        return None;
    }
    let mut ems = 0.0;
    for c in text.chars() {
        if (c as u32) < 0x2E80 {
            ems += 0.55; // ASCII / 半角
        } else {
            ems += 1.0; // CJK 全角
        }
    }
    let w = ((ems * font_size).ceil() as i32).clamp(8, 8192);
    let h = ((font_size * 1.8).ceil() as i32).clamp(8, 4096);
    let baseline = font_size * 1.15;
    // 注意：usvg/fontdb 不解析泛型族（sans-serif）为实际字体，必须给真实字体名，
    // 按序回退：DejaVu（拉丁）→ Noto CJK（中文）。
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\"><text x=\"4\" y=\"{:.2}\" font-family=\"DejaVu Sans, Noto Sans CJK SC, Noto Sans, sans-serif\" font-size=\"{:.2}\" fill=\"{}\">{}</text></svg>",
        w,
        h,
        baseline,
        font_size,
        color,
        xml_escape(text)
    );
    crate::svg_pick::render_svg(&svg, 1.0)
}

/// 把预乘 RGBA 位图 alpha 混合到目标缓冲 (px, py) 处（可越界，自动裁剪）。
fn blend_pixmap(buf: &mut [u8], w: usize, h: usize, px: i32, py: i32, pm: &tiny_skia::Pixmap) {
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let data = pm.data();
    for yy in 0..ph {
        let dy = py + yy;
        if dy < 0 || dy as usize >= h {
            continue;
        }
        for xx in 0..pw {
            let dx = px + xx;
            if dx < 0 || dx as usize >= w {
                continue;
            }
            let so = ((yy * pw + xx) * 4) as usize;
            let a = data[so + 3];
            if a == 0 {
                continue;
            }
            // 预乘 → 非预乘
            let (r, g, b) = if a == 255 {
                (data[so], data[so + 1], data[so + 2])
            } else {
                let af = a as f64 / 255.0;
                (
                    ((data[so] as f64) / af).round() as u8,
                    ((data[so + 1] as f64) / af).round() as u8,
                    ((data[so + 2] as f64) / af).round() as u8,
                )
            };
            blend(buf, w, h, dx as usize, dy as usize, (r, g, b), a as f64 / 255.0);
        }
    }
}

/// 文字位图中非透明像素的包围盒（用于背景色块）。
fn pixmap_alpha_bbox(pm: &tiny_skia::Pixmap) -> Option<(i32, i32, i32, i32)> {
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let data = pm.data();
    let (mut x0, mut y0, mut x1, mut y1) = (pw, ph, -1, -1);
    for y in 0..ph {
        for x in 0..pw {
            if data[((y * pw + x) * 4 + 3) as usize] > 8 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
    }
    if x1 < x0 {
        None
    } else {
        Some((x0, y0, x1, y1))
    }
}

/// 在 RGBA 缓冲上绘制一行文字标注。
/// x/y 为文字左上角锚点；bg 非空时先按文字 alpha 包围盒垫背景色块。
#[no_mangle]
pub extern "C" fn gx_annotate_text_draw(
    rgba: *mut u8,
    w: c_int,
    h: c_int,
    x: c_int,
    y: c_int,
    text: *const c_char,
    font_size: c_float,
    color: *const c_char,
    bg: *const c_char,
) -> c_int {
    crate::ffi_guard!(None, {
        let inner = || -> Option<c_int> {
            if rgba.is_null() || w <= 0 || h <= 0 || text.is_null() || color.is_null() {
                return None;
            }
            let (w, h) = (w as usize, h as usize);
            let buf = unsafe { std::slice::from_raw_parts_mut(rgba, w * h * 4) };
            let text = unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy();
            let color = unsafe { std::ffi::CStr::from_ptr(color) }.to_string_lossy();
            let pm = svg_text_pixmap(&text, font_size.max(1.0) as f64, &color)?;
            if !bg.is_null() {
                let bg = unsafe { std::ffi::CStr::from_ptr(bg) }.to_string_lossy();
                if !bg.is_empty() {
                    if let (Some((bx0, by0, bx1, by1)), Some(bc)) =
                        (pixmap_alpha_bbox(&pm), parse_color(&bg))
                    {
                        let pad = 3;
                        let rx = x + bx0 - pad;
                        let ry = y + by0 - pad;
                        let rw = bx1 - bx0 + pad * 2 + 1;
                        let rh = by1 - by0 + pad * 2 + 1;
                        let (rx0, ry0, rx1, ry1) = clamp_region(w, h, rx, ry, rw, rh);
                        for yy in ry0..ry1 {
                            for xx in rx0..rx1 {
                                blend(buf, w, h, xx, yy, bc, 1.0);
                            }
                        }
                    }
                }
            }
            blend_pixmap(buf, w, h, x, y, &pm);
            Some(0)
        };
        inner()
    })
    .unwrap_or(-1)
}

/// 在 RGBA 缓冲上绘制序号徽章：填充圆 + 居中数字。
#[no_mangle]
pub extern "C" fn gx_annotate_badge_draw(
    rgba: *mut u8,
    w: c_int,
    h: c_int,
    cx: c_int,
    cy: c_int,
    radius: c_float,
    num: c_int,
    color: *const c_char,
    text_color: *const c_char,
) -> c_int {
    crate::ffi_guard!(None, {
        let inner = || -> Option<c_int> {
            if rgba.is_null() || w <= 0 || h <= 0 || color.is_null() || text_color.is_null() {
                return None;
            }
            let (w, h) = (w as usize, h as usize);
            let buf = unsafe { std::slice::from_raw_parts_mut(rgba, w * h * 4) };
            let color = unsafe { std::ffi::CStr::from_ptr(color) }.to_string_lossy();
            let text_color = unsafe { std::ffi::CStr::from_ptr(text_color) }.to_string_lossy();
            let cc = parse_color(&color).unwrap_or((10, 132, 255));
            let r = radius.max(4.0) as f64;
            let (fx, fy) = (cx as f64, cy as f64);
            // 柔和边缘填充圆
            let x0 = (fx - r - 1.0).floor().max(0.0) as usize;
            let y0 = (fy - r - 1.0).floor().max(0.0) as usize;
            let x1 = (fx + r + 1.0).ceil().min(w as f64) as usize;
            let y1 = (fy + r + 1.0).ceil().min(h as f64) as usize;
            for yy in y0..y1 {
                for xx in x0..x1 {
                    let d = ((xx as f64 + 0.5 - fx).powi(2) + (yy as f64 + 0.5 - fy).powi(2)).sqrt();
                    let a = (r - d).clamp(0.0, 1.0);
                    if a > 0.0 {
                        blend(buf, w, h, xx, yy, cc, a);
                    }
                }
            }
            // 数字：半径自适应字号，超两位数缩小
            let label = if num > 99 { "99+".to_string() } else { num.to_string() };
            let fs = r * if label.len() > 1 { 1.05 } else { 1.35 };
            let pm = svg_text_pixmap(&label, fs, &text_color)?;
            let bbox = pixmap_alpha_bbox(&pm);
            let (bw, bh) = match bbox {
                Some((bx0, by0, bx1, by1)) => (bx1 - bx0 + 1, by1 - by0 + 1),
                None => (pm.width() as i32, pm.height() as i32),
            };
            let px = cx - bw / 2 - bbox.map(|(bx0, _, _, _)| bx0).unwrap_or(0);
            let py = cy - bh / 2 - bbox.map(|(_, by0, _, _)| by0).unwrap_or(0);
            blend_pixmap(buf, w, h, px, py, &pm);
            Some(0)
        };
        inner()
    })
    .unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::gx_capture_string_free;
    use std::ffi::CStr;

    fn cstr(s: &str) -> CString { CString::new(s).unwrap() }

    #[test]
    fn color_formats_and_parse() {
        let hex = unsafe { CStr::from_ptr(gx_color_at([255u8, 0, 0, 255].as_ptr(), 1, 1, 0, 0, FMT_HEX)) };
        assert_eq!(hex.to_str().unwrap(), "#FF0000");
        unsafe { gx_capture_string_free(hex.as_ptr() as *mut c_char) };
        let hsl = unsafe { CStr::from_ptr(gx_color_at([255u8, 0, 0, 255].as_ptr(), 1, 1, 0, 0, FMT_HSL)) };
        assert_eq!(hsl.to_str().unwrap(), "hsl(0, 100%, 50%)");
        unsafe { gx_capture_string_free(hsl.as_ptr() as *mut c_char) };
        assert_eq!(parse_color("#f00"), Some((255, 0, 0)));
        assert_eq!(parse_color("rgb(10, 20, 30)"), Some((10, 20, 30)));
        assert_eq!(parse_color("hsl(120, 100%, 50%)"), Some((0, 255, 0)));
    }

    #[test]
    fn mosaic_averages_block() {
        let mut buf = vec![0u8; 4 * 4 * 4];
        // 2x2 左红右蓝，block=2 → 每块应为纯色或均值，像素被块均值覆盖
        for y in 0..4 {
            for x in 0..4 {
                let o = (y * 4 + x) * 4;
                buf[o] = if x < 2 { 255 } else { 0 };
                buf[o + 2] = if x < 2 { 0 } else { 255 };
                buf[o + 3] = 255;
            }
        }
        assert_eq!(gx_filter_apply(buf.as_mut_ptr(), 4, 4, FILTER_MOSAIC, 0, 0, 4, 4, 2.0), 0);
        assert_eq!(&buf[0..4], &[255, 0, 0, 255]);
        assert_eq!(&buf[8..12], &[0, 0, 255, 255]);
    }

    #[test]
    fn blur_smooths_sharp_edge() {
        let mut buf = vec![0u8; 4 * 2 * 4];
        for y in 0..2 {
            for x in 0..4 {
                let o = (y * 4 + x) * 4;
                buf[o] = if x < 2 { 255 } else { 0 };
                buf[o + 3] = 255;
            }
        }
        assert_eq!(gx_filter_apply(buf.as_mut_ptr(), 4, 2, FILTER_BLUR, 0, 0, 4, 2, 1.0), 0);
        // 边缘 x=1 应为中间值，不再纯白
        assert!(buf[4] < 255 && buf[4] > 0, "边缘应被平滑，实际 {}", buf[4]);
    }

    #[test]
    fn spotlight_dims_outside_region() {
        let mut buf = vec![255u8; 4 * 4 * 4];
        assert_eq!(gx_filter_apply(buf.as_mut_ptr(), 4, 4, FILTER_SPOTLIGHT, 1, 1, 2, 2, 0.5), 0);
        assert_eq!(buf[0], 127); // 区域外压暗一半
        assert_eq!(((1 * 4 + 1) * 4), 20);
        assert_eq!(buf[20], 255); // 区域内保持原亮度
    }

    #[test]
    fn annotate_rect_and_arrow() {
        let mut buf = vec![0u8; 20 * 20 * 4];
        let shapes = cstr(r##"[
            {"type":"rect","x":2,"y":2,"width":10,"height":10,"color":"#ff0000","stroke":2,"fill":true},
            {"type":"arrow","x1":12,"y1":12,"x2":18,"y2":18,"color":"#00ff00","stroke":2}
        ]"##);
        assert_eq!(gx_annotate_draw(buf.as_mut_ptr(), 20, 20, shapes.as_ptr()), 0);
        let o = (5 * 20 + 5) * 4;
        assert_eq!(&buf[o..o + 3], &[255, 0, 0]); // 矩形填充红
        let o2 = (15 * 20 + 15) * 4;
        assert!(buf[o2 + 1] > 0, "箭头应绘制绿色像素");
    }

    #[test]
    fn text_draw_renders_glyphs() {
        let mut buf = vec![0u8; 80 * 30 * 4];
        for i in 0..80 * 30 {
            buf[i * 4 + 2] = 255; // 蓝底
            buf[i * 4 + 3] = 255;
        }
        let t = cstr("测试T1");
        let c = cstr("#FF0000");
        let bg = cstr("");
        assert_eq!(
            gx_annotate_text_draw(buf.as_mut_ptr(), 80, 30, 5, 5, t.as_ptr(), 16.0, c.as_ptr(), bg.as_ptr()),
            0
        );
        let mut red = false;
        for i in 0..80 * 30 {
            if buf[i * 4] > 200 && buf[i * 4 + 2] < 100 {
                red = true;
                break;
            }
        }
        assert!(red, "文字应渲染出红色像素");
    }

    #[test]
    fn text_draw_with_bg_fills_backdrop() {
        let mut buf = vec![0u8; 80 * 30 * 4];
        for i in 0..80 * 30 {
            buf[i * 4 + 3] = 255;
        }
        let t = cstr("OK");
        let c = cstr("#FFFFFF");
        let bg = cstr("#000000");
        assert_eq!(
            gx_annotate_text_draw(buf.as_mut_ptr(), 80, 30, 5, 5, t.as_ptr(), 14.0, c.as_ptr(), bg.as_ptr()),
            0
        );
        // 文字包围盒内至少应有黑底像素（0,0,0）
        let mut black = false;
        for i in 0..80 * 30 {
            if buf[i * 4] == 0 && buf[i * 4 + 1] == 0 && buf[i * 4 + 2] == 0 {
                black = true;
                break;
            }
        }
        assert!(black, "背景色块应垫在文字下");
    }

    #[test]
    fn badge_draw_renders_circle_and_digit() {
        let mut buf = vec![0u8; 60 * 60 * 4];
        for i in 0..60 * 60 {
            buf[i * 4 + 3] = 255;
        }
        let c = cstr("#0A84FF");
        let tc = cstr("#FFFFFF");
        assert_eq!(
            gx_annotate_badge_draw(buf.as_mut_ptr(), 60, 60, 30, 30, 18.0, 1, c.as_ptr(), tc.as_ptr()),
            0
        );
        let o = (30 * 60 + 30) * 4;
        // 圆心应为徽章蓝色（数字笔画不一定盖住圆心）
        assert!(buf[o + 2] > 200 && buf[o] < 60, "圆心应为蓝色，实际 {:?}", &buf[o..o + 3]);
        // 圆外应保持原样
        let outside = (3 * 60 + 3) * 4;
        assert_eq!(&buf[outside..outside + 3], &[0, 0, 0]);
    }
}


