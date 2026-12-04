//! SVG 栅格化 + 离屏 ID 颜色缓冲：不规则 SVG 的像素级点击拾取。
//!
//! 分层设计（渲染与命中解耦）：
//!   - 视觉层：resvg 把 SVG 渲染成 tiny-skia::Pixmap，走既有 img→ensure_tex→f.tex
//!     纹理链路（object-fit / DPR / 缓存全部复用 paint.rs / render.rs 现成机制）。
//!   - 命中层：对每个带 id 的 SVG 图元生成唯一 RGB 色的 ID 图（关抗锯齿、去透明度、
//!     去渐变/滤镜），点击时读该点像素颜色反查图元 id（`data-path-id`）。
//!
//! 本模块对应调研报告《resvg颜色拾取方案.md》，最小验证已在独立 POC 通过
//! （8/8 测试 + Xvfb 真机点击），此处为并入主库的生产实现。
//!
//! 关键不变量（对应调研报告第四节「必须避开的坑」）：
//!   1. 抗锯齿：ID 图 `anti_alias=false`，边缘不产生插值色。
//!   2. 预乘 alpha：ID 图全程 alpha=255，读回的预乘值即原色。
//!   3. 渐变/滤镜：ID 图只取图元几何 + 唯一纯色，不受视觉层 paint 影响。
//!   4. stroke-only：fill 缺失但有 stroke 时用描边几何生成 ID。
//!   5. 坐标一致性：视觉图与 ID 图共用同一 viewBox 尺寸与 DPR 变换。
//!   6. 颜色容量：顺序索引编码，背景保留纯黑 id=0。

use std::collections::HashMap;
use std::fs;
use std::sync::{Mutex, OnceLock};

use tiny_skia::{Color, FillRule, Paint, Pixmap, Shader, Stroke, Transform};
use usvg::{Node, Tree};

/// 背景保留色 id（纯黑），可点图元 id 从 1 开始。
pub(crate) const BACKGROUND_ID: u32 = 0;

/// 顺序索引 -> RGB 颜色（低位在前：r=低8位，g=中8位，b=高8位）。
#[inline]
pub(crate) fn id_to_color(id: u32) -> (u8, u8, u8) {
    ((id & 0xff) as u8, ((id >> 8) & 0xff) as u8, ((id >> 16) & 0xff) as u8)
}

#[inline]
fn pack_color(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

/// 一张 SVG 的拾取数据：ID 图 + color→id 表 + id→label 表 + 逻辑尺寸。
pub(crate) struct SvgPickMap {
    pub(crate) pixels: Vec<u8>, // RGBA, 长度 = w*h*4
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// SVG 逻辑尺寸（viewBox / width/height），供 object-fit 逆映射。
    pub(crate) logical_w: f32,
    pub(crate) logical_h: f32,
    pub(crate) color_to_id: HashMap<u32, u32>,
    pub(crate) id_to_label: HashMap<u32, String>,
}

impl SvgPickMap {
    /// 从 SVG 字节构建 ID 图。`render_dpr`：ID 图相对逻辑尺寸的放大倍率。
    pub(crate) fn build(svg: &[u8], render_dpr: f32) -> Result<Self, String> {
        let opt = usvg::Options::default();
        let tree = Tree::from_data(svg, &opt).map_err(|e| format!("usvg parse: {:?}", e))?;
        let size = tree.size();
        let lw = size.width();
        let lh = size.height();
        let w = ((lw * render_dpr).round().max(1.0)) as u32;
        let h = ((lh * render_dpr).round().max(1.0)) as u32;

        let mut pixmap = Pixmap::new(w, h).ok_or("svg id pixmap alloc failed")?;
        pixmap.fill(Color::from_rgba8(0, 0, 0, 255)); // 背景保留色，全程不透明

        let mut color_to_id = HashMap::new();
        let mut id_to_label = HashMap::new();
        let mut next_id = 1u32;
        let dpr_t = Transform::from_scale(render_dpr, render_dpr);

        collect_paths(tree.root(), &mut |geom| {
            let label = geom.label;
            if label.is_empty() || label == "bg" {
                return;
            }
            let id = next_id;
            next_id += 1;
            let (r, g, b) = id_to_color(id);
            color_to_id.insert(pack_color(r, g, b), id);
            id_to_label.insert(id, label);

            let paint = Paint {
                shader: Shader::SolidColor(Color::from_rgba8(r, g, b, 255)),
                anti_alias: false, // 关抗锯齿：边缘不产生插值色
                ..Paint::default()
            };
            let dev_t = dpr_t.pre_concat(geom.abs_transform);
            let Some(path) = geom.path.transform(dev_t) else { return };
            match geom.stroke {
                None => pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None),
                Some(stroke) => pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None),
            }
        });

        Ok(Self {
            pixels: pixmap.take(),
            width: w,
            height: h,
            logical_w: lw,
            logical_h: lh,
            color_to_id,
            id_to_label,
        })
    }

    /// 读设备像素 RGBA。
    pub(crate) fn pixel_rgba(&self, px: u32, py: u32) -> Option<(u8, u8, u8, u8)> {
        if px >= self.width || py >= self.height {
            return None;
        }
        let i = ((py * self.width + px) * 4) as usize;
        Some((self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]))
    }

    /// 设备像素坐标拾取，返回 (id, label)。背景返回 None。
    pub(crate) fn pick_pixel(&self, px: u32, py: u32) -> Option<(u32, String)> {
        let (r, g, b, _a) = self.pixel_rgba(px, py)?;
        let packed = pack_color(r, g, b);
        if packed == BACKGROUND_ID {
            return None;
        }
        let id = *self.color_to_id.get(&packed)?;
        let label = match self.id_to_label.get(&id) {
            Some(s) => s.clone(),
            None => String::new(),
        };
        Some((id, label))
    }
}

/// 单个图元抽取的几何（abs_transform 已含祖先链）。
struct PickGeom {
    label: String,
    abs_transform: Transform,
    path: tiny_skia::Path,
    /// Some=stroke-only 描边图元；None=填充图元。
    stroke: Option<Stroke>,
}

/// 递归抽取每个图元「绝对变换后」的几何。usvg 的 abs_transform() 已含祖先链。
fn collect_paths(group: &usvg::Group, out: &mut impl FnMut(PickGeom)) {
    for node in group.children() {
        match node {
            Node::Group(g) => collect_paths(g, out),
            Node::Path(p) => {
                let abs_t = p.abs_transform();
                let Some(path) = p.data().clone().transform(abs_t) else { continue };
                if p.fill().is_some() {
                    out(PickGeom {
                        label: p.id().to_string(),
                        abs_transform: Transform::identity(), // 几何已应用 abs_t
                        path,
                        stroke: None,
                    });
                } else if let Some(s) = p.stroke() {
                    let stroke = s.to_tiny_skia();
                    out(PickGeom {
                        label: p.id().to_string(),
                        abs_transform: Transform::identity(),
                        path,
                        stroke: Some(stroke),
                    });
                }
            }
            Node::Image(_) | Node::Text(_) => {
                // 最小实现不覆盖位图/文本图元；真实工程可按 bbox 生成命中盒。
            }
        }
    }
}

// ---------------------------------------------------------------------------
// resvg 视觉栅格化 + 缓存
// ---------------------------------------------------------------------------

/// SVG 视觉图栅格化缓存：key = (src, dpr)，value = Pixmap。
static VISUAL_CACHE: OnceLock<Mutex<HashMap<(String, u32), Option<Pixmap>>>> = OnceLock::new();
/// ID 图缓存：key = (src, dpr 的千分比)，value = SvgPickMap。
static PICK_CACHE: OnceLock<Mutex<HashMap<(String, u32), Option<std::sync::Arc<SvgPickMap>>>>> = OnceLock::new();

/// 把任意 src 归一化为 SVG 字节：data URI（base64 / percent / 裸文本）或本地文件路径。
/// 非 SVG 源返回 None。
fn svg_bytes(src: &str) -> Option<Vec<u8>> {
    let src = src.trim();
    let raw: Vec<u8> = if let Some(payload) = src.strip_prefix("data:") {
        let comma = payload.find(',')?;
        let meta = &payload[..comma];
        let body = &payload[comma + 1..];
        let low = meta.to_ascii_lowercase();
        if low.contains("svg") {
            if low.contains("base64") {
                base64_decode(body.trim())?
            } else {
                percent_decode(body)
            }
        } else {
            return None; // 非 svg data URI（如 png）交给 image.rs
        }
    } else if src.starts_with('<') {
        src.as_bytes().to_vec() // 直接内联 SVG 文本
    } else if src.starts_with("http://") || src.starts_with("https://") {
        return None;
    } else {
        // 本地文件：只接受 .svg 后缀，避免误读其它图片。
        if !src.to_ascii_lowercase().ends_with(".svg") {
            return None;
        }
        fs::read(src).ok()?
    };
    // 确认确实是 SVG（含 <svg 标记），避免把 arbitrary base64 误判为 SVG。
    let head = String::from_utf8_lossy(&raw[..raw.len().min(512)]).to_ascii_lowercase();
    if head.contains("<svg") {
        Some(raw)
    } else {
        None
    }
}

/// resvg 栅格化：SVG src → Pixmap（按 dpr 放大）。None 表示非 SVG 或渲染失败。
/// 缓存失败值避免每帧重试。
pub(crate) fn render_svg(src: &str, dpr: f32) -> Option<Pixmap> {
    let bucket = (dpr * 1000.0).round() as u32;
    let cache = VISUAL_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (src.trim().to_string(), bucket);
    if let Some(hit) = cache.lock().ok()?.get(&key) {
        return hit.clone();
    }
    let result = (|| {
        let bytes = svg_bytes(src)?;
        let opt = usvg::Options::default();
        let tree = Tree::from_data(&bytes, &opt).ok()?;
        let sz = tree.size();
        let w = ((sz.width() * dpr).round().max(1.0)) as u32;
        let h = ((sz.height() * dpr).round().max(1.0)) as u32;
        let mut pix = Pixmap::new(w, h)?;
        // 背景透明：SVG 自身可能带背景 rect；透明处由后续 bg 合成。
        resvg::render(&tree, Transform::from_scale(dpr, dpr), &mut pix.as_mut());
        Some(pix)
    })();
    cache.lock().ok()?.insert(key, result.clone());
    result
}

/// 取 SVG 的 ID 图（按 src+dpr 缓存）。None 表示非 SVG 或构建失败。
pub(crate) fn pick_map(src: &str, dpr: f32) -> Option<std::sync::Arc<SvgPickMap>> {
    let bucket = (dpr * 1000.0).round() as u32;
    let cache = PICK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (src.trim().to_string(), bucket);
    if let Some(hit) = cache.lock().ok()?.get(&key) {
        return hit.clone();
    }
    let result = (|| {
        let bytes = svg_bytes(src)?;
        SvgPickMap::build(&bytes, dpr).ok().map(std::sync::Arc::new)
    })();
    cache.lock().ok()?.insert(key, result.clone());
    result
}

/// 是否是可栅格化的 SVG 源（供 paint.rs 判断是否登记 SVG 拾取区）。
pub(crate) fn is_svg_src(src: &str) -> bool {
    svg_bytes(src).is_some()
}

// ---------------------------------------------------------------------------
// base64 / percent 解码（与 image.rs 同语义，本模块独立以避免耦合私有函数）
// ---------------------------------------------------------------------------

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    for &c in s.as_bytes() {
        if c == b'=' { break; }
        if matches!(c, b'\n' | b'\r' | b' ' | b'\t') { continue; }
        let v = val(c)?;
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn percent_decode(s: &str) -> Vec<u8> {
    fn hex(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="480" height="320" viewBox="0 0 480 320">
      <rect id="bg" x="0" y="0" width="480" height="320" fill="#101018"/>
      <path id="blob-a" d="M 30 60 C 100 20, 190 40, 180 120 C 170 200, 100 220, 55 190 C 15 160, 15 110, 30 60 Z" fill="#e8543f"/>
      <path id="blob-b" d="M 160 100 C 250 70, 340 110, 330 190 C 320 260, 240 270, 190 230 C 150 195, 140 130, 160 100 Z" fill="#3d8bfd"/>
      <path id="ring-c" d="M 400 160 m -45 0 a 45 45 0 1 0 90 0 a 45 45 0 1 0 -90 0" fill="none" stroke="#ffd23f" stroke-width="14"/>
    </svg>"##;

    #[test]
    fn id_codec_reversible() {
        // 色表键统一用 pack_color（build 写入与 pick 读取同一函数），
        // 验证：不同 id 编码出不同颜色、且合法 id 不撞背景纯黑。
        let mut seen = std::collections::HashSet::new();
        for id in [1u32, 2, 255, 256, 65535] {
            let (r, g, b) = id_to_color(id);
            let packed = pack_color(r, g, b);
            assert_ne!(packed, BACKGROUND_ID, "合法 id 不能撞背景色");
            assert!(seen.insert(packed), "id={} 颜色冲突", id);
        }
    }

    #[test]
    fn visual_render_and_pick_are_size_aligned() {
        let src = "data:image/svg+xml;base64,"; // 仅测试 svg_bytes 判定路径的健壮性
        assert!(!is_svg_src(src), "空 base64 不应误判为 SVG");
        let pix = render_svg_from_bytes(SVG, 2.0);
        assert_eq!((pix.width(), pix.height()), (960, 640));
        let pm = SvgPickMap::build(SVG, 2.0).unwrap();
        assert_eq!((pm.width, pm.height), (960, 640));
    }

    fn render_svg_from_bytes(bytes: &[u8], dpr: f32) -> Pixmap {
        let opt = usvg::Options::default();
        let tree = Tree::from_data(bytes, &opt).unwrap();
        let sz = tree.size();
        let w = ((sz.width() * dpr).round()) as u32;
        let h = ((sz.height() * dpr).round()) as u32;
        let mut pix = Pixmap::new(w, h).unwrap();
        resvg::render(&tree, Transform::from_scale(dpr, dpr), &mut pix.as_mut());
        pix
    }

    #[test]
    fn pick_interior_overlap_stroke_and_background() {
        let pm = SvgPickMap::build(SVG, 2.0).unwrap();
        let at = |x: f32, y: f32| pm.pick_pixel((x * 2.0) as u32, (y * 2.0) as u32).map(|(_, l)| l);
        assert_eq!(at(80.0, 120.0), Some("blob-a".into()));
        assert_eq!(at(260.0, 170.0), Some("blob-b".into()));
        assert_eq!(at(172.0, 150.0), Some("blob-b".into()), "重叠区命中 z 序上层");
        assert_eq!(at(400.0, 115.0), Some("ring-c".into()), "stroke-only 命中");
        assert_eq!(at(400.0, 160.0), None, "环心空洞穿透");
        assert_eq!(at(460.0, 30.0), None, "背景穿透");
    }

    #[test]
    fn no_aa_interpolation_and_opaque_alpha() {
        let pm = SvgPickMap::build(SVG, 2.0).unwrap();
        for &(x, y) in &[(80.0, 120.0), (260.0, 170.0), (172.0, 150.0), (400.0, 115.0)] {
            let (r, g, b, a) = pm.pixel_rgba((x * 2.0) as u32, (y * 2.0) as u32).unwrap();
            assert_eq!(a, 255, "ID 图必须全程不透明");
            assert!(pm.color_to_id.contains_key(&pack_color(r, g, b)), "读到插值色 {:?}", (r, g, b));
        }
    }
}
