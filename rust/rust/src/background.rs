//! CSS 背景图链路（background-image / size / position / repeat）。
//! 解析结构与 Skia 端 skia/background.go 严格对齐；绘制在 render.rs。
//!
//! 支持的语法（与 Web 浏览器一致，三端口径统一）：
//!   background-image: url(...) | "<data URI>" | "none"
//!   background-size: auto（默认） | cover | contain | "W" | "W H"（px 或 %）
//!   background-position: "0% 0%"（默认） | center/top/left/right/bottom | "X Y"（px 或 %）
//!   background-repeat: repeat（默认） | no-repeat | repeat-x | repeat-y
//!
//! 所有解析失败静默回退默认值，后端永不因脏 props 崩溃。

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BgSizeKind {
    Auto,
    Cover,
    Contain,
    Length,
    Percent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BgSize {
    pub kind: BgSizeKind,
    pub w: f32,
    pub h: f32,
}
impl Default for BgSize {
    fn default() -> Self {
        Self { kind: BgSizeKind::Auto, w: 0.0, h: 0.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BgPosUnit {
    Px,
    Pct,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BgPosValue {
    pub unit: BgPosUnit,
    pub v: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BgPosition {
    pub x: BgPosValue,
    pub y: BgPosValue,
}
impl Default for BgPosition {
    fn default() -> Self {
        Self {
            x: BgPosValue { unit: BgPosUnit::Pct, v: 0.0 },
            y: BgPosValue { unit: BgPosUnit::Pct, v: 0.0 },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum BgRepeat {
    #[default]
    Tile,
    None,
    X,
    Y,
}

#[derive(Clone, Debug, Default)]
pub struct BackgroundImage {
    pub src: String,
    pub size: BgSize,
    pub pos: BgPosition,
    pub repeat: BgRepeat,
}

/// 从 Props 解析背景图链路。
pub fn parse_background_image(props: &HashMap<String, String>) -> BackgroundImage {
    let mut r = BackgroundImage::default();
    if let Some(v) = props.get("background-image") {
        r.src = parse_image_src(v);
    }
    if let Some(v) = props.get("background-size") {
        r.size = parse_background_size(v);
    }
    if let Some(v) = props.get("background-position") {
        r.pos = parse_background_position(v);
    }
    if let Some(v) = props.get("background-repeat") {
        r.repeat = parse_background_repeat(v);
    }
    r
}

/// 从 background-image 值里提取 src：去 url() 包裹与引号。
pub fn parse_image_src(s: &str) -> String {
    let mut v = s.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("none") {
        return String::new();
    }
    let lower = v.to_ascii_lowercase();
    if lower.starts_with("url(") && v.ends_with(')') {
        v = v[4..v.len() - 1].trim();
    }
    if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) {
        v = &v[1..v.len() - 1];
    }
    v.trim().to_string()
}

fn parse_bg_len(s: &str) -> (f32, bool) {
    let s = s.trim().to_ascii_lowercase();
    if s.is_empty() || s == "auto" {
        return (0.0, false);
    }
    if let Some(pct) = s.strip_suffix('%') {
        if let Ok(v) = pct.parse::<f32>() {
            return (v / 100.0, true);
        }
        return (0.0, true);
    }
    let num = s.strip_suffix("px").unwrap_or(&s);
    match num.parse::<f32>() {
        Ok(v) => (v.max(0.0), false),
        Err(_) => (0.0, false),
    }
}

pub fn parse_background_size(s: &str) -> BgSize {
    let v = s.trim().to_ascii_lowercase();
    match v.as_str() {
        "" | "auto" => return BgSize::default(),
        "cover" => return BgSize { kind: BgSizeKind::Cover, w: 0.0, h: 0.0 },
        "contain" => return BgSize { kind: BgSizeKind::Contain, w: 0.0, h: 0.0 },
        _ => {}
    }
    let parts: Vec<&str> = v.split_whitespace().collect();
    if parts.is_empty() {
        return BgSize::default();
    }
    let a = parts[0];
    let b = if parts.len() >= 2 { parts[1] } else { "auto" };
    let (w, wp) = parse_bg_len(a);
    let (h, hp) = parse_bg_len(b);
    if !wp && !hp {
        BgSize { kind: BgSizeKind::Length, w, h }
    } else {
        BgSize { kind: BgSizeKind::Percent, w, h }
    }
}

fn pos_keyword(s: &str) -> Option<BgPosValue> {
    match s.trim().to_ascii_lowercase().as_str() {
        "left" | "top" => Some(BgPosValue { unit: BgPosUnit::Pct, v: 0.0 }),
        "center" => Some(BgPosValue { unit: BgPosUnit::Pct, v: 0.5 }),
        "right" | "bottom" => Some(BgPosValue { unit: BgPosUnit::Pct, v: 1.0 }),
        _ => None,
    }
}

fn is_h_kw(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "left" | "right")
}
fn is_v_kw(s: &str) -> bool {
    matches!(s.trim().to_ascii_lowercase().as_str(), "top" | "bottom")
}

pub fn parse_background_position(s: &str) -> BgPosition {
    let mut p = BgPosition::default();
    let v = s.trim().to_ascii_lowercase();
    if v.is_empty() {
        return p;
    }
    let parts: Vec<&str> = v.split_whitespace().collect();
    if parts.is_empty() {
        return p;
    }
    if parts.len() == 1 {
        if let Some(kw) = pos_keyword(parts[0]) {
            p.x = kw;
            p.y = BgPosValue { unit: BgPosUnit::Pct, v: 0.5 };
            return p;
        }
    }
    if parts.len() == 2 {
        if let (Some(a), Some(b)) = (pos_keyword(parts[0]), pos_keyword(parts[1])) {
            let (ah, av) = (is_h_kw(parts[0]), is_v_kw(parts[0]));
            let (bh, bv) = (is_h_kw(parts[1]), is_v_kw(parts[1]));
            if ah || bv {
                (p.x, p.y) = (a, b);
            } else if av || bh {
                (p.x, p.y) = (b, a);
            } else if parts[0] == "center" {
                (p.x, p.y) = (b, a);
            } else {
                (p.x, p.y) = (a, b);
            }
            return p;
        }
    }
    // 数值形式
    let (xv, xp) = parse_bg_len(parts[0]);
    p.x = BgPosValue { unit: if xp { BgPosUnit::Pct } else { BgPosUnit::Px }, v: xv };
    if parts.len() >= 2 {
        let (yv, yp) = parse_bg_len(parts[1]);
        p.y = BgPosValue { unit: if yp { BgPosUnit::Pct } else { BgPosUnit::Px }, v: yv };
    } else {
        p.y = BgPosValue { unit: BgPosUnit::Pct, v: 0.5 };
    }
    p
}

pub fn parse_background_repeat(s: &str) -> BgRepeat {
    match s.trim().to_ascii_lowercase().as_str() {
        "no-repeat" => BgRepeat::None,
        "repeat-x" => BgRepeat::X,
        "repeat-y" => BgRepeat::Y,
        _ => BgRepeat::Tile,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_src() {
        assert_eq!(parse_image_src("url(foo.png)"), "foo.png");
        assert_eq!(parse_image_src("url(\"data:image/png;base64,AAA\")"), "data:image/png;base64,AAA");
        assert_eq!(parse_image_src("none"), "");
    }

    #[test]
    fn parse_size() {
        assert_eq!(parse_background_size("cover").kind, BgSizeKind::Cover);
        let s = parse_background_size("100px 50px");
        assert_eq!((s.kind, s.w, s.h), (BgSizeKind::Length, 100.0, 50.0));
        let s = parse_background_size("50% 25%");
        assert_eq!((s.kind, s.w, s.h), (BgSizeKind::Percent, 0.5, 0.25));
    }

    #[test]
    fn parse_position() {
        let p = parse_background_position("center");
        assert_eq!((p.x.v, p.y.v), (0.5, 0.5));
        let p = parse_background_position("right bottom");
        assert_eq!((p.x.v, p.y.v), (1.0, 1.0));
        let p = parse_background_position("10px 20px");
        assert_eq!((p.x.unit, p.x.v, p.y.v), (BgPosUnit::Px, 10.0, 20.0));
    }

    #[test]
    fn parse_repeat() {
        assert_eq!(parse_background_repeat("no-repeat"), BgRepeat::None);
        assert_eq!(parse_background_repeat("repeat-x"), BgRepeat::X);
    }
}

/// tile_size：按 background-size 计算单个平铺单元的绘制尺寸。
/// 返回 (tw,th)，与 Skia bgTileSize 同口径。
pub fn tile_size(sz: BgSize, bw: f32, bh: f32, iw: f32, ih: f32) -> (f32, f32) {
    if iw <= 0.0 || ih <= 0.0 {
        return (0.0, 0.0);
    }
    match sz.kind {
        BgSizeKind::Cover => {
            let s = (bw / iw).max(bh / ih);
            (iw * s, ih * s)
        }
        BgSizeKind::Contain => {
            let s = (bw / iw).min(bh / ih);
            (iw * s, ih * s)
        }
        BgSizeKind::Length => {
            let mut w = sz.w;
            let mut h = sz.h;
            if h <= 0.0 {
                if w > 0.0 { h = w * ih / iw; } else { (w, h) = (iw, ih); }
            }
            if w <= 0.0 { w = iw; }
            (w, h)
        }
        BgSizeKind::Percent => {
            let mut w = bw * sz.w;
            let mut h = bh * sz.h;
            if sz.h <= 0.0 {
                if sz.w > 0.0 { h = w * ih / iw; } else { (w, h) = (iw, ih); }
            }
            (w, h)
        }
        BgSizeKind::Auto => (iw, ih),
    }
}

/// origin：按 background-position 计算首块左上角偏移。
pub fn origin(pos: BgPosValue, container: f32, tile: f32) -> f32 {
    match pos.unit {
        BgPosUnit::Pct => (container - tile) * pos.v,
        BgPosUnit::Px => pos.v,
    }
}

/// tile_range：覆盖容器所需的平铺下标区间（含负），带 512 上限防呆。
pub fn tile_range(origin: f32, tile: f32, container: f32) -> (i32, i32) {
    if tile <= 0.0 {
        return (0, 0);
    }
    let mut from = (-origin / tile).floor() as i32;
    let mut to = ((container - origin) / tile).ceil() as i32;
    const MAX: i32 = 512;
    if from < -MAX { from = -MAX; }
    if to > MAX { to = MAX; }
    (from, to)
}
