//! resvg + ID 颜色缓冲：像素级点击拾取核心（最小验证）
//!
//! 原理：
//!   1. usvg 解析 SVG，取出每个带 id 的图元的「绝对变换后几何」(abs transform 的 path)。
//!   2. 生成一张 ID 图：每个图元填充一个唯一 RGB 色（关闭抗锯齿、去掉渐变/透明度）。
//!      背景用保留色（纯黑，id=0）。
//!   3. 点击时把视口坐标换算到 SVG 局部坐标 × DPR，读 ID 图该像素颜色，反查 id。
//!
//! 关键点（调研报告「必须避开的坑」在此逐条落地）：
//!   - AA：ID 图用 Paint{anti_alias:false}，边缘不产生插值色。
//!   - 预乘 alpha：ID 图全程 alpha=255，读回的 premultiplied 值即原色。
//!   - 渐变/滤镜：ID 图只取几何 + 唯一纯色，天然无污染。
//!   - stroke-only：fill 缺失但 stroke 存在时，用描边几何生成 ID。
//!   - 坐标一致性：viewBox/transform/DPR 由 build 时的 size 与 pick 时的换算共用一份参数。

use std::collections::HashMap;

use tiny_skia::{Color, FillRule, Paint, Pixmap, Shader, Stroke, Transform};
use usvg::{Node, Tree};

/// 保留的背景色（纯黑）。id 从 1 开始编码，避免与背景冲突。
pub const BACKGROUND_ID: u32 = 0;

/// 把顺序索引编码成 RGB 颜色。
/// 使用「低位在前」的紧凑编码：r=低8位，g=中8位，b=高8位。
/// 这样 id 1 -> (1,0,0)，id 256 -> (0,1,0)，便于人工辨认且容量 2^24。
/// 跳过会与纯黑背景混淆的 0 值（调用方保证 id>=1）。
pub fn id_to_color(id: u32) -> (u8, u8, u8) {
    ((id & 0xff) as u8, ((id >> 8) & 0xff) as u8, ((id >> 16) & 0xff) as u8)
}

/// 颜色反查 id，是 id_to_color 的逆运算。
pub fn color_to_id(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | ((g as u32) << 8) | ((b as u32) << 16)
}

/// 一张 SVG 的拾取数据：ID 图 pixmap + color->id 表 + id->几何 元数据。
pub struct PickMap {
    /// ID 图像素（全程不透明）。
    pub pixels: Vec<u8>, // RGBA，长度 = w*h*4
    pub width: u32,
    pub height: u32,
    /// 颜色(打包为 0xRRGGBB) -> 图元 id。
    pub color_to_id: HashMap<u32, u32>,
    /// id -> svg 中的原始 id 字符串。
    pub id_to_label: HashMap<u32, String>,
    /// 渲染时的 DPR（pick 坐标换算用）。
    pub dpr: f32,
}

impl PickMap {
    /// 从 SVG 源文件构建拾取数据。
    ///
    /// `dpr`：设备像素比。ID 图分辨率 = SVG 逻辑尺寸 × dpr。
    pub fn build(svg_bytes: &[u8], dpr: f32) -> Result<Self, String> {
        let opt = usvg::Options {
            // 关闭字体相关 feature 解析依赖，纯几何验证不需要系统字体。
            font_size: 12.0,
            ..usvg::Options::default()
        };
        let tree = Tree::from_data(svg_bytes, &opt).map_err(|e| format!("usvg parse: {:?}", e))?;

        let size = tree.size();
        let w = (size.width() * dpr).round().max(1.0) as u32;
        let h = (size.height() * dpr).round().max(1.0) as u32;

        let mut pixmap = Pixmap::new(w, h).ok_or("pixmap alloc failed")?;
        // 背景：保留色纯黑，alpha=255（避免预乘 alpha 干扰）。
        pixmap.fill(Color::from_rgba8(0, 0, 0, 255));

        let mut color_to_id = HashMap::new();
        let mut id_to_label = HashMap::new();
        let mut next_id: u32 = 1;

        let root = tree.root();
        collect_paths(root, dpr, &mut |geom| {
            let label = geom.label.clone();
            if label.is_empty() || label == "bg" {
                return; // 背景 / 无 id 图元不分配拾取色
            }
            let id = next_id;
            next_id += 1;
            let (r, g, b) = id_to_color(id);
            let packed = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
            color_to_id.insert(packed, id);
            id_to_label.insert(id, label);

            let paint = Paint {
                shader: Shader::SolidColor(Color::from_rgba8(r, g, b, 255)),
                anti_alias: false, // 关键：关闭抗锯齿，边缘不产生插值色
                ..Paint::default()
            };
            match &geom.geom {
                Geom::Fill(path) => {
                    pixmap.fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
                }
                Geom::Stroke { path, stroke } => {
                    pixmap.stroke_path(path, &paint, stroke, Transform::identity(), None);
                }
            }
        });

        Ok(Self {
            pixels: pixmap.take(),
            width: w,
            height: h,
            color_to_id,
            id_to_label,
            dpr,
        })
    }

    /// 从 ID 图构建一个 resvg 可直接渲染的 Pixmap（用于生成可视化 ID 图 PNG）。
    pub fn as_pixmap(&self) -> Pixmap {
        Pixmap::new(self.width, self.height).unwrap()
    }

    /// 由 ID 图像素生成可视化 PNG（把编码色原样写出，便于人工查看/调试）。
    pub fn write_debug_png(&self, path: &std::path::Path) -> Result<(), String> {
        let mut pm = self.as_pixmap();
        pm.pixels_mut()
            .copy_from_slice(&self.pixels_to_premul());
        pm.save_png(path).map_err(|e| format!("save png: {:?}", e))
    }

    fn pixels_to_premul(&self) -> Vec<tiny_skia::PremultipliedColorU8> {
        pixels_to_premul(&self.pixels)
    }

    /// 生成「命中区域可视化图」：把暗色编码映射到明亮调色板，便于肉眼验证
    /// 每个 id 的拾取区域形状（曲线边缘、重叠、stroke 环）是否符合预期。
    pub fn write_hitmap_png(&self, path: &std::path::Path) -> Result<(), String> {
        // 明亮且彼此区分度高的调色板；id 超出长度时循环取色。
        let palette: &[(u8, u8, u8)] = &[
            (232, 84, 63),   // 1 红
            (61, 139, 253),  // 2 蓝
            (255, 210, 63),  // 3 黄
            (80, 200, 120),  // 4 绿
            (186, 104, 200), // 5 紫
        ];
        let mut out: Vec<u8> = Vec::with_capacity(self.pixels.len());
        for c in self.pixels.chunks_exact(4) {
            let packed = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | c[2] as u32;
            let (r, g, b) = if packed == 0 {
                (16, 16, 24) // 背景保留色 -> 深色
            } else {
                let id = self.color_to_id.get(&packed).copied().unwrap_or(0) as usize;
                palette[(id.saturating_sub(1)) % palette.len()]
            };
            out.extend_from_slice(&[r, g, b, 255]);
        }
        let mut pm = self.as_pixmap();
        pm.pixels_mut()
            .copy_from_slice(&pixels_to_premul(&out));
        pm.save_png(path).map_err(|e| format!("save hitmap png: {:?}", e))
    }

    /// 设备像素坐标拾取（真机点击用：点击点即 ID 图像素坐标，无需再乘 DPR）。
    /// 返回 (id, label, 读到的 RGBA)。背景返回 None。
    pub fn pick_pixel(&self, px: u32, py: u32) -> Option<(u32, String, (u8, u8, u8, u8))> {
        let (r, g, b, a) = self.pixel_rgba(px, py)?;
        let packed = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        if packed == 0 {
            return None;
        }
        let id = *self.color_to_id.get(&packed)?;
        let label = self.id_to_label.get(&id)?.clone();
        Some((id, label, (r, g, b, a)))
    }

    /// 直接读设备像素 (px, py) 的 RGBA。
    pub fn pixel_rgba(&self, px: u32, py: u32) -> Option<(u8, u8, u8, u8)> {
        if px >= self.width || py >= self.height {
            return None;
        }
        let i = ((py * self.width + px) * 4) as usize;
        Some((self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]))
    }

    /// 拾取：输入 SVG 逻辑坐标 (x, y)，返回命中的图元 id 与标签。
    /// 背景或未命中返回 None。
    pub fn pick(&self, x: f32, y: f32) -> Option<(u32, String)> {
        let px = (x * self.dpr).round() as u32;
        let py = (y * self.dpr).round() as u32;
        let (r, g, b, _a) = self.pixel_rgba(px, py)?;
        let packed = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
        if packed == 0 {
            return None; // 背景保留色
        }
        let id = *self.color_to_id.get(&packed)?;
        let label = self.id_to_label.get(&id)?.clone();
        Some((id, label))
    }

    /// 带 3x3 邻域多数投票的拾取（抗锯齿边缘兜底）。
    /// 直接用精确色匹配；边缘若读到插值色（不在色表），取邻域中出现最多的合法 id。
    pub fn pick_with_neighborhood(&self, x: f32, y: f32) -> Option<(u32, String)> {
        if let Some(hit) = self.pick(x, y) {
            return Some(hit);
        }
        let cx = (x * self.dpr).round() as i64;
        let cy = (y * self.dpr).round() as i64;
        let mut counts: HashMap<u32, usize> = HashMap::new();
        for dy in -1..=1 {
            for dx in -1..=1 {
                let (px, py) = (cx + dx, cy + dy);
                if px < 0 || py < 0 || px >= self.width as i64 || py >= self.height as i64 {
                    continue;
                }
                let (r, g, b, _) = self.pixel_rgba(px as u32, py as u32).unwrap();
                let packed = ((r as u32) << 16) | ((g as u32) << 8) | b as u32;
                if packed == 0 {
                    continue;
                }
                if let Some(&id) = self.color_to_id.get(&packed) {
                    *counts.entry(id).or_insert(0) += 1;
                }
            }
        }
        let best = counts.into_iter().max_by_key(|&(_, c)| c)?;
        let label = self.id_to_label.get(&best.0)?.clone();
        Some((best.0, label))
    }
}

/// RGBA bytes -> tiny-skia 预乘像素数组。ID 图全程 alpha=255，预乘值等于原值。
fn pixels_to_premul(rgba: &[u8]) -> Vec<tiny_skia::PremultipliedColorU8> {
    rgba.chunks_exact(4)
        .map(|c| tiny_skia::PremultipliedColorU8::from_rgba(c[0], c[1], c[2], c[3]).unwrap())
        .collect()
}

/// 单个图元提取出的几何（已应用绝对变换）。
enum Geom {
    Fill(tiny_skia::Path),
    Stroke {
        path: tiny_skia::Path,
        stroke: Stroke,
    },
}

struct PickGeom {
    label: String,
    geom: Geom,
}

/// 递归遍历 usvg 树，抽出每个图元「绝对变换后」的几何。
/// 注意：usvg 的 Path.abs_transform() 已包含从根到该节点的完整祖先变换链，
/// 所以这里只需再左乘一个 DPR 缩放，就与视觉图 resvg 渲染的坐标系完全一致。
fn collect_paths(group: &usvg::Group, dpr: f32, out: &mut impl FnMut(PickGeom)) {
    let dpr_transform = Transform::from_scale(dpr, dpr);
    for node in group.children() {
        match node {
            Node::Group(g) => collect_paths(g, dpr, out),
            Node::Path(p) => {
                let label = p.id().to_string();
                let dev_transform = dpr_transform.pre_concat(p.abs_transform());
                let transformed = p.data().clone().transform(dev_transform);
                let Some(path) = transformed else { continue };

                if p.fill().is_some() {
                    out(PickGeom { label, geom: Geom::Fill(path) });
                } else if let Some(s) = p.stroke() {
                    // stroke-only：用 usvg 自带的转换拿到 tiny-skia Stroke，
                    // 宽度按 DPR 放大（几何已放大，描边宽度也必须同步）。
                    let mut stroke = s.to_tiny_skia();
                    stroke.width = (stroke.width * dpr).max(0.5);
                    out(PickGeom { label, geom: Geom::Stroke { path, stroke } });
                }
            }
            Node::Image(_) | Node::Text(_) => {
                // 最小验证不覆盖位图/文本图元；真实工程可按 bbox 生成命中盒。
            }
        }
    }
}
