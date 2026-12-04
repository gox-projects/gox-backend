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
    /// 从 SVG 字节构建 ID 图（便捷入口，供测试/独立调用）。
    pub(crate) fn build(svg: &[u8], render_dpr: f32) -> Result<Self, String> {
        let opt = usvg::Options::default();
        let tree = Tree::from_data(svg, &opt).map_err(|e| format!("usvg parse: {:?}", e))?;
        Self::build_from_tree(&tree, render_dpr)
    }

    /// 从已解析的 usvg Tree 构建 ID 图。生产路径复用视觉图的同一次解析，
    /// 避免同一 SVG 被解析两遍。`render_dpr`：ID 图相对逻辑尺寸的放大倍率。
    pub(crate) fn build_from_tree(tree: &Tree, render_dpr: f32) -> Result<Self, String> {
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
            // 关键：保持 path 为「局部坐标」，把整体变换（dpr × 绝对变换）交给
            // fill_path/stroke_path 的 transform 参数。这样 stroke-width 会随变换
            // 正确缩放（SVG vector-effect 默认跟随缩放），与 resvg 视觉图一致；
            // 若先 transform(path) 再用 identity 描边，描边宽度不会放大，导致
            // 非等比 viewBox / transform scale 下 ID 图比视觉图窄而漏点。
            let dev_t = dpr_t.pre_concat(geom.abs_transform);
            match geom.stroke {
                None => pixmap.fill_path(&geom.path, &paint, FillRule::Winding, dev_t, None),
                Some(stroke) => pixmap.stroke_path(&geom.path, &paint, &stroke, dev_t, None),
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
                // 保留局部 path，由 build 把 (dpr × abs_t) 作为 transform 参数传入，
                // 使 stroke-width / dash 随变换缩放，与 resvg 视觉图口径一致。
                let path = p.data().clone();
                if p.fill().is_some() {
                    out(PickGeom {
                        label: p.id().to_string(),
                        abs_transform: abs_t,
                        path,
                        stroke: None,
                    });
                } else if let Some(s) = p.stroke() {
                    let stroke = s.to_tiny_skia();
                    out(PickGeom {
                        label: p.id().to_string(),
                        abs_transform: abs_t,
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

/// 单个缓存表的容量上限。超过时清空整表（SVG src 数量有限，结构简单且
/// 命中率优先；避免每帧新 src 导致 HashMap 无界增长）。
const CACHE_CAP: usize = 256;

/// 一次解析的 SVG：视觉栅格化与 ID 图构建共享同一棵树，避免重复解析。
#[derive(Clone)]
struct ParsedSvg {
    tree: std::sync::Arc<Tree>,
}

/// 统一解析缓存：key = src（已 trim），value = None 表示非 SVG/坏 SVG（负缓存）。
static PARSED_CACHE: OnceLock<Mutex<HashMap<String, Option<ParsedSvg>>>> = OnceLock::new();
/// SVG 视觉图栅格化缓存：key = (src, dpr 的千分比)，value = Pixmap。
static VISUAL_CACHE: OnceLock<Mutex<HashMap<(String, u32), Option<Pixmap>>>> = OnceLock::new();
/// ID 图缓存：key = (src, dpr 的千分比)，value = SvgPickMap。
static PICK_CACHE: OnceLock<Mutex<HashMap<(String, u32), Option<std::sync::Arc<SvgPickMap>>>>> = OnceLock::new();

/// 解析 SVG 源（带负缓存）：同一 src 只做一次字节解码 + usvg 解析。
fn parsed_svg(src: &str) -> Option<ParsedSvg> {
    let key = src.trim();
    if let Some(hit) = PARSED_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
        .lock().ok()?.get(key)
    {
        return hit.clone();
    }
    let result = svg_bytes(key).and_then(|bytes| {
        let opt = usvg::Options::default();
        Tree::from_data(&bytes, &opt).ok().map(|tree| ParsedSvg { tree: std::sync::Arc::new(tree) })
    });
    if let Ok(mut guard) = PARSED_CACHE.get_or_init(|| Mutex::new(HashMap::new())).lock() {
        if guard.len() >= CACHE_CAP { guard.clear(); }
        guard.insert(key.to_string(), result.clone());
    }
    result
}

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
        let parsed = parsed_svg(src)?; // 复用解析缓存（与 ID 图共享同一棵树）
        let tree = &parsed.tree;
        let sz = tree.size();
        let w = ((sz.width() * dpr).round().max(1.0)) as u32;
        let h = ((sz.height() * dpr).round().max(1.0)) as u32;
        let mut pix = Pixmap::new(w, h)?;
        // 背景透明：SVG 自身可能带背景 rect；透明处由后续 bg 合成。
        resvg::render(tree, Transform::from_scale(dpr, dpr), &mut pix.as_mut());
        Some(pix)
    })();
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= CACHE_CAP { guard.clear(); }
        guard.insert(key, result.clone());
    }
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
        let parsed = parsed_svg(src)?; // 复用解析缓存（与视觉图共享同一棵树）
        SvgPickMap::build_from_tree(&parsed.tree, dpr).ok().map(std::sync::Arc::new)
    })();
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= CACHE_CAP { guard.clear(); }
        guard.insert(key, result.clone());
    }
    result
}

/// 是否是可栅格化的 SVG 源（供 paint.rs 判断是否登记 SVG 拾取区）。
/// 通过统一解析缓存判定，同一 src 每帧只做一次字节解码 + 解析。
pub(crate) fn is_svg_src(src: &str) -> bool {
    parsed_svg(src).is_some()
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

    // ---- 边界场景：stroke 宽度随变换缩放 ----
    #[test]
    fn stroke_width_scales_with_dpr() {
        const S: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
          <path id="hline" d="M 10 50 L 90 50" fill="none" stroke="#000" stroke-width="10"/>
        </svg>"##;
        let pm = SvgPickMap::build(S, 2.0).unwrap();
        assert_eq!((pm.width, pm.height), (200, 200));
        // 中心线 y=100(dev)，stroke-width=10 逻辑 × dpr2 = 20dev，半宽 10dev。
        assert!(pm.pick_pixel(100, 100).is_some(), "线中心应命中");
        assert!(pm.pick_pixel(100, 106).is_some(), "距中心 6dev 应命中(半宽 10)");
        assert!(pm.pick_pixel(100, 114).is_none(), "距中心 14dev 应穿透");
    }

    // ---- 边界场景：嵌套 group transform + 渐变 + 滤镜不污染 ID 图 ----
    #[test]
    fn gradient_filter_nested_group_pickable() {
        const S: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
          <defs>
            <linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
              <stop offset="0" stop-color="red"/><stop offset="1" stop-color="blue"/>
            </linearGradient>
            <filter id="blur"><feGaussianBlur stdDeviation="2"/></filter>
          </defs>
          <g transform="translate(10,10)">
            <g transform="scale(2)">
              <rect id="nested" x="5" y="5" width="20" height="20" fill="url(#g)" filter="url(#blur)"/>
            </g>
          </g>
        </svg>"##;
        let pm = SvgPickMap::build(S, 1.0).unwrap();
        // rect 局部 (5,5)-(25,25) → scale2 (10,10)-(50,50) → translate(10,10) (20,20)-(60,60)
        assert_eq!(pm.pick_pixel(40, 40).map(|(_, l)| l), Some("nested".into()),
            "嵌套变换 + 渐变 + 滤镜图元仍应拾取纯 ID 色");
        assert!(pm.pick_pixel(70, 70).is_none(), "图元外应穿透");
    }

    // ---- 边界场景：非等比 viewBox ----
    #[test]
    fn non_uniform_viewbox_alignment() {
        const S: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100" viewBox="0 0 100 100">
          <rect id="r" x="10" y="10" width="40" height="40" fill="#000"/>
        </svg>"##;
        let pm = SvgPickMap::build(S, 1.0).unwrap();
        assert_eq!((pm.width, pm.height), (200, 100));
        // viewBox 100x100 → viewport 200x100: scale(2,1)。rect (10,10)-(50,50) → (20,10)-(100,50)
        assert_eq!(pm.pick_pixel(60, 30).map(|(_, l)| l), Some("r".into()));
        assert!(pm.pick_pixel(150, 80).is_none());
    }

    // ---- 边界场景：dasharray 描边的虚实分段 ----
    #[test]
    fn dasharray_stroke_segments() {
        const S: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
          <path id="dashed" d="M 10 50 L 90 50" fill="none" stroke="#000" stroke-width="10" stroke-dasharray="20 20"/>
        </svg>"##;
        let pm = SvgPickMap::build(S, 1.0).unwrap();
        assert_eq!(pm.pick_pixel(15, 50).map(|(_, l)| l), Some("dashed".into()), "dash 实线段应命中");
        assert!(pm.pick_pixel(45, 50).is_none(), "dash 间隔应穿透");
    }

    // ---- 边界场景：text/image 不生成 ID 命中盒 ----
    #[test]
    fn text_and_image_do_not_create_hits() {
        const S: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100" viewBox="0 0 100 100">
          <text id="label" x="10" y="50" font-size="20">Hi</text>
        </svg>"##;
        let pm = SvgPickMap::build(S, 1.0).unwrap();
        assert!(pm.pick_pixel(20, 45).is_none(), "text 图元不应生成独立 ID 命中盒");
    }

    // ---- 性能/缓存：视觉图与 ID 图共用解析缓存，重复调用命中同一份数据 ----
    #[test]
    fn shared_parse_cache_and_stable_pick() {
        let src = "data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><path id='p' d='M5 5 L35 5 L35 35 L5 35 Z' fill='#123456'/></svg>";
        assert!(is_svg_src(src), "内联 SVG 应识别");
        let a = pick_map(src, 1.0).unwrap();
        let b = pick_map(src, 1.0).unwrap();
        // 同一 src+dpr 命中同一 Arc（缓存生效，未重复构建 ID 图）。
        assert!(std::sync::Arc::ptr_eq(&a, &b), "重复取 ID 图应命中同一缓存项");
        assert_eq!(a.pick_pixel(20, 20).map(|(_, l)| l), Some("p".into()));
        // 视觉图也走同一解析缓存且可正常渲染。
        assert!(render_svg(src, 1.0).is_some());
    }

    // ---- 性能/缓存：坏 SVG / 非 SVG 走负缓存，行为稳定 ----
    #[test]
    fn negative_cache_for_non_svg() {
        let bad = "data:image/png;base64,iVBORw0KGgo=";
        assert!(!is_svg_src(bad), "png data URI 不应误判为 SVG");
        assert!(!is_svg_src(bad), "负缓存后仍不误判");
        assert!(pick_map(bad, 1.0).is_none());
    }
}
