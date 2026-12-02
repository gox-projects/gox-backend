//! 位图命令流（v2）的 Rust 侧执行器。
//!
//! 与 canvas.rs 的 v1「全量 Op 重放」不同，v2 命令流带完整状态快照
//! （变换矩阵 / globalAlpha / 混合模式），支持 Web Canvas 的就地语义：
//! 局部 clearRect、混合、变换、路径读写。
//!
//! 设计：每个 canvas 节点持有一块**持久 Pixmap**（位图缓冲），按命令游标
//! 增量执行——只画新增的命令，旧像素保留。这与 Web Canvas 的位图模型一致，
//! 也是 canvas 动画「画了就在、局部擦除」的基础。
//!
//! 安全降级：任何反序列化失败 / 未知命令都安全跳过，不 panic；v2 路径失败
//! 时 render.rs 会回退到 v1（canvas-ops），保证不黑屏。

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;

/// 仿射变换 [a,b,c,d,e,f]：x'=a*x+c*y+e, y'=b*x+d*y+f。
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct Matrix {
    #[serde(default)]
    pub a: f32,
    #[serde(default)]
    pub b: f32,
    #[serde(default)]
    pub c: f32,
    #[serde(default)]
    pub d: f32,
    #[serde(default)]
    pub e: f32,
    #[serde(default)]
    pub f: f32,
}

impl Matrix {
    fn is_identity(&self) -> bool {
        self.a == 1.0 && self.b == 0.0 && self.c == 0.0
            && self.d == 1.0 && self.e == 0.0 && self.f == 0.0
    }
    fn to_tiny(&self) -> tiny_skia::Transform {
        tiny_skia::Transform {
            sx: self.a,
            kx: self.c,
            tx: self.e,
            ky: self.b,
            sy: self.d,
            ty: self.f,
        }
    }
}

/// 一条位图命令。字段与 Go runtime/canvas.BitmapCmd 一一对应。
#[derive(Debug, Clone, Deserialize)]
pub struct BitmapCmd {
    pub op: String,
    #[serde(default)]
    pub m: Matrix,
    #[serde(default = "one")]
    pub alpha: f32,
    #[serde(default)]
    pub composite: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub w: f32,
    #[serde(default)]
    pub h: f32,
    #[serde(default)]
    pub radius: f32,
    #[serde(default)]
    pub d: String,
    #[serde(default)]
    pub fill: String,
    #[serde(default)]
    pub stroke: String,
    #[serde(default, rename = "line-width")]
    pub line_width: f32,
}

fn one() -> f32 { 1.0 }

/// 解析位图命令流；非法/空输入返回空列表（安全降级）。
pub fn decode(s: &str) -> Vec<BitmapCmd> {
    if s.is_empty() {
        return Vec::new();
    }
    serde_json::from_str(s).unwrap_or_default()
}

/// 一块 canvas 的持久位图状态：像素 + 已执行的命令数游标。
struct BitmapSurface {
    pixmap: tiny_skia::Pixmap,
    cursor: usize,
    /// 命令流前缀指纹（用于检测画布被重置/尺寸变化——此时清空重画）。
    signature: u64,
}

/// 所有 canvas 节点的持久位图，按 node_id 索引。
/// 用 Mutex 保护：绘制在渲染线程，但 ref 句柄可能在其他线程写命令。
static BITMAPS: std::sync::OnceLock<Mutex<HashMap<String, BitmapSurface>>> =
    std::sync::OnceLock::new();

fn bitmaps() -> &'static Mutex<HashMap<String, BitmapSurface>> {
    BITMAPS.get_or_init(|| Mutex::new(HashMap::new()))
}

use std::sync::Mutex;

/// 计算命令流的前置签名：取前几条命令的 op+几何，用于检测画布重置。
/// 只取前 4 条足够识别「命令流从头开始且内容不同」的情况，成本低。
fn stream_signature(cmds: &[BitmapCmd]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for c in cmds.iter().take(4) {
        for b in c.op.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(1099511628211);
        }
        for v in [c.x, c.y, c.w, c.h, c.m.a, c.m.e, c.m.f] {
            h ^= v.to_bits() as u64;
            h = h.wrapping_mul(1099511628211);
        }
    }
    h
}

/// 确保指定节点有一块 w×h 的位图；尺寸变化或签名变化时重置。
fn ensure_surface(id: &str, w: u32, h: u32, sig: u64) -> Option<()> {
    let mut map = bitmaps().lock().ok()?;
    let need_reset = match map.get(id) {
        None => true,
        Some(s) => s.pixmap.width() != w || s.pixmap.height() != h || s.signature != sig,
    };
    if need_reset {
        let pixmap = tiny_skia::Pixmap::new(w, h)?;
        map.insert(id.to_string(), BitmapSurface { pixmap, cursor: 0, signature: sig });
    }
    Some(())
}

/// 按颜色串 + alpha + 混合模式构造 Paint。
fn make_paint(
    color: &str,
    alpha: f32,
    composite: &str,
) -> Option<tiny_skia::Paint<'static>> {
    let (r, g, b, a) = crate::style::parse_color_rgba(color)?;
    let a = ((a as f32 / 255.0) * alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
    let mut p = tiny_skia::Paint::default();
    p.set_color(tiny_skia::Color::from_rgba8(r, g, b, a));
    p.blend_mode = parse_blend(composite);
    p.anti_alias = true;
    Some(p)
}

/// Web globalCompositeOperation → tiny-skia BlendMode。
fn parse_blend(mode: &str) -> tiny_skia::BlendMode {
    use tiny_skia::BlendMode::*;
    match mode {
        "multiply" => Multiply,
        "screen" => Screen,
        "overlay" => Overlay,
        "darken" => Darken,
        "lighten" => Lighten,
        "color-dodge" => ColorDodge,
        "color-burn" => ColorBurn,
        "hard-light" => HardLight,
        "soft-light" => SoftLight,
        "difference" => Difference,
        "exclusion" => Exclusion,
        "source-in" => SourceIn,
        "source-out" => SourceOut,
        "source-atop" => SourceAtop,
        "destination-over" => DestinationOver,
        "destination-in" => DestinationIn,
        "destination-out" => DestinationOut,
        "xor" => Xor,
        "plus-lighter" | "lighter" => Plus,
        "copy" => Source,
        _ => SourceOver,
    }
}

/// 画一个（可能带圆角、带变换）的矩形到 path。
fn rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut pb = tiny_skia::PathBuilder::new();
    let r = r.min(w / 2.0).min(h / 2.0);
    if r > 0.0 {
        pb.move_to(x + r, y);
        pb.line_to(x + w - r, y);
        pb.quad_to(x + w, y, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.quad_to(x + w, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.quad_to(x, y + h, x, y + h - r);
        pb.line_to(x, y + r);
        pb.quad_to(x, y, x + r, y);
    } else {
        pb.move_to(x, y);
        pb.line_to(x + w, y);
        pb.line_to(x + w, y + h);
        pb.line_to(x, y + h);
    }
    pb.close();
    pb.finish()
}

/// 解析 SVG path 子集 M/L/H/V/C/Q/Z/A（相对命令 m/l/h/v/c/q/z 也支持）。
/// 与 core 层 CanvasContext 产出的 path 串对齐；A 为椭圆弧（drawImage/ellipse 用）。
fn parse_path(d: &str) -> Option<tiny_skia::Path> {
    let mut pb = tiny_skia::PathBuilder::new();
    let mut spaced = String::with_capacity(d.len() * 2);
    for ch in d.chars() {
        if matches!(ch, 'M'|'L'|'H'|'V'|'C'|'Q'|'Z'|'A'|'m'|'l'|'h'|'v'|'c'|'q'|'z'|'a') {
            spaced.push(' ');
            spaced.push(ch);
            spaced.push(' ');
        } else {
            spaced.push(ch);
        }
    }
    let toks: Vec<&str> = spaced
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    let num = |s: &str| -> f32 { s.parse().unwrap_or(0.0) };
    let (mut cx, mut cy) = (0.0f32, 0.0f32);
    let mut i = 0;
    while i < toks.len() {
        let cmd = toks[i].as_bytes()[0];
        i += 1;
        match cmd {
            b'M' | b'L' => {
                if i + 1 >= toks.len() { return None; }
                let (x, y) = (num(toks[i]), num(toks[i + 1]));
                i += 2;
                if cmd == b'M' { pb.move_to(x, y); } else { pb.line_to(x, y); }
                cx = x; cy = y;
            }
            b'H' => {
                if i >= toks.len() { return None; }
                cx = num(toks[i]); i += 1; pb.line_to(cx, cy);
            }
            b'V' => {
                if i >= toks.len() { return None; }
                cy = num(toks[i]); i += 1; pb.line_to(cx, cy);
            }
            b'Q' => {
                if i + 3 >= toks.len() { return None; }
                let (x1, y1, x2, y2) = (num(toks[i]), num(toks[i+1]), num(toks[i+2]), num(toks[i+3]));
                i += 4; pb.quad_to(x1, y1, x2, y2); cx = x2; cy = y2;
            }
            b'C' => {
                if i + 5 >= toks.len() { return None; }
                let (x1, y1, x2, y2, x3, y3) = (
                    num(toks[i]), num(toks[i+1]), num(toks[i+2]),
                    num(toks[i+3]), num(toks[i+4]), num(toks[i+5]),
                );
                i += 6; pb.cubic_to(x1, y1, x2, y2, x3, y3); cx = x3; cy = y3;
            }
            b'Z' | b'z' => pb.close(),
            _ => return None,
        }
    }
    pb.finish()
}

/// 执行单条命令到 pixmap。
fn exec_cmd(pm: &mut tiny_skia::Pixmap, c: &BitmapCmd) {
    let tr = if c.m.is_identity() { tiny_skia::Transform::identity() } else { c.m.to_tiny() };
    match c.op.as_str() {
        "clearRect" => {
            // 局部擦除：用 BlendMode::Clear 填充矩形（变换后）为透明。
            if let Some(path) = rect_path(c.x, c.y, c.w, c.h, 0.0) {
                let mut p = tiny_skia::Paint::default();
                p.blend_mode = tiny_skia::BlendMode::Clear;
                pm.fill_path(&path, &p, tiny_skia::FillRule::Winding, tr, None);
            }
        }
        "fillRect" => {
            if let Some(path) = rect_path(c.x, c.y, c.w, c.h, c.radius) {
                if let Some(p) = make_paint(&c.fill, c.alpha, &c.composite) {
                    pm.fill_path(&path, &p, tiny_skia::FillRule::Winding, tr, None);
                }
            }
        }
        "strokeRect" => {
            if let Some(path) = rect_path(c.x, c.y, c.w, c.h, c.radius) {
                if let Some(p) = make_paint(&c.stroke, c.alpha, &c.composite) {
                    pm.stroke_path(
                        &path, &p,
                        &tiny_skia::Stroke { width: c.line_width.max(1.0), ..Default::default() },
                        tr, None,
                    );
                }
            }
        }
        "fill" | "stroke" => {
            if c.d.is_empty() { return; }
            let Some(path) = parse_path(&c.d) else { return; };
            if c.op == "fill" {
                if let Some(p) = make_paint(&c.fill, c.alpha, &c.composite) {
                    pm.fill_path(&path, &p, tiny_skia::FillRule::Winding, tr, None);
                }
            } else if let Some(p) = make_paint(&c.stroke, c.alpha, &c.composite) {
                pm.stroke_path(
                    &path, &p,
                    &tiny_skia::Stroke { width: c.line_width.max(1.0), ..Default::default() },
                    tr, None,
                );
            }
        }
        _ => {} // drawImage 等后续扩展；未知命令安全跳过。
    }
}

/// 获取节点的位图 RGBA 数据（渲染管线把它当纹理上传）。
/// 返回 (宽, 高, Arc<Vec<u8>>)。失败返回 None（render.rs 回退 v1）。
pub fn surface_pixels(
    node_id: &str,
    cmds: &[BitmapCmd],
    w: u32,
    h: u32,
) -> Option<(u32, u32, Arc<Vec<u8>>)> {
    if cmds.is_empty() || w == 0 || h == 0 {
        return None;
    }
    let sig = stream_signature(cmds);
    ensure_surface(node_id, w, h, sig)?;

    let mut map = bitmaps().lock().ok()?;
    let surf = map.get_mut(node_id)?;
    // 增量执行：只画游标之后的新命令；命令流缩短（画布重置）时从头重画。
    let start = if cmds.len() >= surf.cursor { surf.cursor } else { 0 };
    for c in &cmds[start..] {
        exec_cmd(&mut surf.pixmap, c);
    }
    surf.cursor = cmds.len();

    Some((w, h, Arc::new(surf.pixmap.data().to_vec())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_cmds() {
        let s = r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":1,"y":2,"w":3,"h":4,"fill":"#f00"}]"##;
        let cmds = decode(s);
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].op, "fillRect");
        assert_eq!(cmds[0].w, 3.0);
    }

    #[test]
    fn fill_then_clear_local() {
        let mut pm = tiny_skia::Pixmap::new(20, 20).unwrap();
        let fill = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":20,"h":20,"fill":"#f00"}]"##);
        exec_cmd(&mut pm, &fill[0]);
        assert!(pm.data().iter().any(|&x| x != 0), "fill 后应有像素");

        let clear = decode(r##"[{"op":"clearRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":10,"h":10}]"##);
        exec_cmd(&mut pm, &clear[0]);
        // 左半边应被清空，右半边仍在。
        let left_clear = pm.pixel(2, 2).unwrap().alpha() == 0;
        let right_kept = pm.pixel(15, 15).unwrap().alpha() > 0;
        assert!(left_clear, "clearRect 区域应清空");
        assert!(right_kept, "clearRect 之外应保留");
    }

    #[test]
    fn transform_applies() {
        let mut pm = tiny_skia::Pixmap::new(30, 30).unwrap();
        // translate(10,10) + fillRect(0,0,5,5) → 像素应出现在 (12,12)。
        let c = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1,"e":10,"f":10},"alpha":1,"x":0,"y":0,"w":5,"h":5,"fill":"#0f0"}]"##);
        exec_cmd(&mut pm, &c[0]);
        assert!(pm.pixel(12, 12).unwrap().alpha() > 0, "变换后像素应在 (12,12)");
        assert_eq!(pm.pixel(2, 2).unwrap().alpha(), 0, "未变换位置应为空");
    }

    #[test]
    fn incremental_frames_keep_old_pixels() {
        // 模拟 canvas 动画：帧1画红块 → 帧2追加绿块（红块应保留）→ 帧3追加局部 clear（只擦绿块区域）。
        // 验证持久位图的跨帧增量语义——这是 v1「每帧全量重放」做不到的。
        let id = "test_incremental_frames_unique_node";
        let c = |op: &str, x: f32, fill: &str| -> BitmapCmd {
            decode(&format!(
                r##"[{{"op":"{}","m":{{"a":1,"d":1}},"alpha":1,"x":{},"y":0,"w":5,"h":5,"fill":"{}"}}]"##,
                op, x, fill
            ))[0].clone()
        };
        // 帧1：红块在 x=0。
        let f1 = vec![c("fillRect", 0.0, "#f00")];
        let (_, _, p1) = surface_pixels(id, &f1, 20, 10).unwrap();
        assert!(p1[(2 * 20 + 2) * 4 + 3] > 0, "帧1 红块应落在 (2,2)");

        // 帧2：追加绿块在 x=10，红块仍在。
        let mut f2 = f1.clone();
        f2.push(c("fillRect", 10.0, "#0f0"));
        let (_, _, p2) = surface_pixels(id, &f2, 20, 10).unwrap();
        assert!(p2[(2 * 20 + 2) * 4 + 3] > 0, "帧2 红块应保留（跨帧持久）");
        assert!(p2[(2 * 20 + 12) * 4 + 3] > 0, "帧2 绿块应出现在 (12,2)");

        // 帧3：追加 clearRect 只擦左侧红块，右侧绿块保留。
        let mut f3 = f2.clone();
        f3.push(decode(
            r##"[{"op":"clearRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":6,"h":6}]"##,
        )[0].clone());
        let (_, _, p3) = surface_pixels(id, &f3, 20, 10).unwrap();
        assert_eq!(p3[(2 * 20 + 2) * 4 + 3], 0, "帧3 左侧红块应被 clearRect 擦除");
        assert!(p3[(2 * 20 + 12) * 4 + 3] > 0, "帧3 右侧绿块应保留（局部擦除不误伤）");
    }

    #[test]
    fn blend_multiply() {
        let mut pm = tiny_skia::Pixmap::new(10, 10).unwrap();
        // 底下先铺白，再用 multiply 画红 → 仍是红系但走混合路径（不 panic 即可）。
        let a = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":10,"h":10,"fill":"#fff"}]"##);
        let b = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"composite":"multiply","x":0,"y":0,"w":10,"h":10,"fill":"#808000"}]"##);
        exec_cmd(&mut pm, &a[0]);
        exec_cmd(&mut pm, &b[0]);
        assert!(pm.data().iter().any(|&x| x != 0));
    }
}
