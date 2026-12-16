//! CPU 接管后端：tiny-skia 软光栅实现与 Wgpu 后端完全相同的 GpuFrame 语义。
//!
//! 设计口径（与 GPU 后端一致，保证后端切换视觉语义不变）：
//!   - gamma 空间预乘 alpha 混合（tiny-skia Pixmap 原生即此口径）；
//!   - 圆角矩形走 tiny-skia 路径 + 抗锯齿填充（GPU 端为 SDF 软边，1px 级
//!     差异可接受，形状语义相同）；
//!   - 渐变与 Go/Skia 端同算法：CSS 角度方向向量 + 投影渐变线；
//!   - 裁剪按矩形交集硬裁（GPU 端为 scissor，同为硬边）；
//!   - 纹理按预乘处理，UV 窗口最近邻取样（GPU 端为线性取样，微差可接受）。

use crate::{GpuFrame, Glyph, GlyphKind, Prim, Quad, Tex, MAX_STOPS};

/// CPU 后端：无 GPU 依赖，纯软光栅。纹理缓存按 (id, key) 去重。
pub struct CpuBackend {
    textures: std::collections::HashMap<u32, (tiny_skia::Pixmap, u64)>,
}

impl Default for CpuBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuBackend {
    pub fn new() -> Self {
        CpuBackend { textures: std::collections::HashMap::new() }
    }

    /// 渲染一帧到像素缓冲（RGBA8 预乘）。供 C ABI / 无 GPU 环境呈现，
    /// 也供 Rust 单测做像素级断言。
    pub fn render(&mut self, frame: &GpuFrame) -> tiny_skia::Pixmap {
        let mut pm = tiny_skia::Pixmap::new(frame.w.max(1), frame.h.max(1))
            .expect("pixmap alloc");
        pm.fill(tiny_skia::Color::from_rgba8(
            frame.clear[0] as u8, frame.clear[1] as u8,
            frame.clear[2] as u8, frame.clear[3] as u8,
        ));
        self.apply(&mut pm, frame);
        pm
    }

    /// 把一帧绘制到已有画布（GPU 不可用时 Rust 后端把结果 blit 上屏）。
    pub fn apply(&mut self, pm: &mut tiny_skia::Pixmap, frame: &GpuFrame) {
        self.sync_textures(frame);
        for prim in &frame.prims {
            match prim {
                Prim::Quad(q) => self.paint_quad(pm, q),
                Prim::Tex(t) => self.paint_tex(pm, t),
                Prim::Glyph(g) => self.paint_glyph(pm, g),
            }
        }
    }

    fn sync_textures(&mut self, frame: &GpuFrame) {
        for up in &frame.uploads {
            let hit = self.textures.get(&up.id).map(|(_, k)| *k == up.key).unwrap_or(false);
            if hit {
                continue;
            }
            if let Some(size) = tiny_skia::IntSize::from_wh(up.w.max(1), up.h.max(1)) {
                if let Some(pm) = tiny_skia::Pixmap::from_vec((*up.data).clone(), size) {
                    self.textures.insert(up.id, (pm, up.key));
                }
            }
        }
        // 淘汰本帧未引用的纹理（防泄漏）。
        let live: std::collections::HashSet<u32> =
            frame.uploads.iter().map(|u| u.id).collect();
        self.textures.retain(|id, _| live.contains(id));
    }

    fn paint_quad(&self, pm: &mut tiny_skia::Pixmap, q: &Quad) {
        use tiny_skia::{Color, FillRule, Paint, Transform};
        let [x, y, w, h] = q.rect;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        // transform:rotate：绕盒中心旋转（对齐 WGSL rot_center）。identity 时 no-op。
        let xf = if q.rotate != 0.0 {
            Transform::from_rotate_at(q.rotate, x + w * 0.5, y + h * 0.5)
        } else {
            Transform::identity()
        };
        let Some(path) = round_rect_path_pow(x, y, w, h, q.radius, q.corner_pow) else { return };
        if let Some(g) = &q.grad {
            // GradientStop 字段是 pub(crate)：先按 pos 排序源数据再构造。
            let mut sorted = g.stops.iter().take(MAX_STOPS).collect::<Vec<_>>();
            if sorted.is_empty() {
                return;
            }
            sorted.sort_by(|a, b| a[0].partial_cmp(&b[0]).unwrap_or(std::cmp::Ordering::Equal));
            let stops: Vec<tiny_skia::GradientStop> = sorted.iter().map(|s| {
                tiny_skia::GradientStop::new(
                    s[0].clamp(0.0, 1.0),
                    Color::from_rgba8(s[1] as u8, s[2] as u8, s[3] as u8, s[4] as u8),
                )
            }).collect();
            let (dx, dy) = (g.dx, g.dy);
            if dx == 0.0 && dy == 0.0 {
                return; // 无方向：上层语义保证不会出现
            }
            let len = crate::gradient_line_len(w, h, dx, dy);
            let cx = x + w / 2.0;
            let cy = y + h / 2.0;
            let start = tiny_skia::Point::from_xy(cx - dx * len, cy - dy * len);
            let end = tiny_skia::Point::from_xy(cx + dx * len, cy + dy * len);
            if let Some(shader) = tiny_skia::LinearGradient::new(
                start, end, stops, tiny_skia::SpreadMode::Pad, Transform::identity(),
            ) {
                let mut p = Paint::default();
                p.shader = shader;
                p.anti_alias = true;
                pm.fill_path(&path, &p, FillRule::Winding, xf, None);
            }
            return;
        }
        let a = q.color[3].clamp(0.0, 255.0) as u8;
        if a == 0 {
            return;
        }
        let mut p = Paint::default();
        p.set_color(Color::from_rgba8(q.color[0] as u8, q.color[1] as u8, q.color[2] as u8, a));
        p.anti_alias = true;
        if q.border > 0.0 {
            // 内侧描边（CSS border 语义，与 GPU shader cov(d)-cov(d+bw) 同几何）：
            // 描边环完整落在元素边界内侧，外轮廓 = 元素边界，内轮廓 = 内缩 bw。
            // 用两条同向子路径 + EvenOdd 填充规则得到环；圆角处内外半径差恒为 bw，
            // 覆盖率与直边一致，避免旧 stroke_path 带心描边在圆角处 ~2× 亮斑。
            let bw = q.border;
            let ix = x + bw;
            let iy = y + bw;
            let iw = (w - 2.0 * bw).max(0.0);
            let ih = (h - 2.0 * bw).max(0.0);
            let inner = round_rect_path_pow(ix, iy, iw, ih, (q.radius - bw).max(0.0), q.corner_pow)
                .unwrap_or_else(|| round_rect_path(ix, iy, iw, ih, 0.0).unwrap());
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_path(&path);
            pb.push_path(&inner);
            if let Some(ring) = pb.finish() {
                pm.fill_path(&ring, &p, FillRule::EvenOdd, xf, None);
            }
        } else {
            pm.fill_path(&path, &p, FillRule::Winding, xf, None);
        }
    }

    fn paint_tex(&mut self, pm: &mut tiny_skia::Pixmap, t: &Tex) {
        let Some((src, _)) = self.textures.get(&t.id) else { return };
        let [x, y, w, h] = t.rect;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let [u0, v0, u1, v1] = t.uv;
        let uw = (u1 - u0).max(1.0);
        let vh = (v1 - v0).max(1.0);
        // 最近邻取 UV 窗口（整数化）；窗口裁进源图范围内。
        let ix0 = (u0.max(0.0) as u32).min(src.width().saturating_sub(1));
        let iy0 = (v0.max(0.0) as u32).min(src.height().saturating_sub(1));
        let uw_i = (uw as u32).clamp(1, src.width() - ix0);
        let vh_i = (vh as u32).clamp(1, src.height() - iy0);
        let Some(win) = window_pixmap(src, ix0, iy0, uw_i, vh_i) else { return };

        let sx = w / uw_i as f32;
        let sy = h / vh_i as f32;
        // 缩放到目标尺寸的临时画布 + 圆角遮罩（遮罩坐标系与临时画布一致，
        // 再整体贴回主画布——修正旧实现 mask 相对坐标错位的问题）。
        let dw = (w.max(1.0) as u32).min(4096);
        let dh = (h.max(1.0) as u32).min(4096);
        let Some(mut dst) = tiny_skia::Pixmap::new(dw, dh) else { return };
        dst.draw_pixmap(0, 0, win.as_ref(), &tiny_skia::PixmapPaint::default(),
            tiny_skia::Transform::from_row(sx, 0.0, 0.0, sy, 0.0, 0.0), None);
        if t.radius > 0.0 {
            if let Some(path) = round_rect_path_pow(0.0, 0.0, dw as f32, dh as f32, t.radius, t.corner_pow) {
                let mut mask = tiny_skia::Mask::new(dw, dh).expect("mask alloc");
                mask.fill_path(&path, tiny_skia::FillRule::Winding, true,
                    tiny_skia::Transform::identity());
                // 用遮罩把 dst 的圆角外像素清零（预乘域直接乘 alpha）。
                let mask_data = mask.data();
                for (px, m) in dst.data_mut().chunks_exact_mut(4).zip(mask_data.chunks_exact(1)) {
                    let ma = m[0] as u32;
                    px[0] = (px[0] as u32 * ma / 255) as u8;
                    px[1] = (px[1] as u32 * ma / 255) as u8;
                    px[2] = (px[2] as u32 * ma / 255) as u8;
                    px[3] = (px[3] as u32 * ma / 255) as u8;
                }
            }
        }
        scale_alpha(&mut dst, t.alpha.clamp(0.0, 1.0));
        // transform:rotate：绕盒中心旋转贴回主画布（对齐 WGSL rot_center）。
        let xf = if t.rotate != 0.0 {
            tiny_skia::Transform::from_rotate_at(t.rotate, x + w * 0.5, y + h * 0.5)
        } else {
            tiny_skia::Transform::identity()
        };
        pm.draw_pixmap(x as i32, y as i32, dst.as_ref(),
            &tiny_skia::PixmapPaint::default(), xf, None);
    }

    /// 字形四边形：与 WGSL `tex_fs` 三分支逐项对齐（Mask=coverage×tint，
    /// Color=保留栅格色×调制×opacity），输出预乘，复用 draw_pixmap 做源上合成。
    /// atlas 数据按直通 alpha 读取（premul=false，与 coverage 诊断口径一致），
    /// 逐像素做染色运算——不能像 paint_tex 那样直接把整张图贴上来（那样无法染色）。
    fn paint_glyph(&mut self, pm: &mut tiny_skia::Pixmap, g: &Glyph) {
        let Some((src, _)) = self.textures.get(&g.atlas_id) else { return };
        let [x, y, w, h] = g.rect;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let [u0, v0, u1, v1] = g.uv;
        let uw = (u1 - u0).max(1.0);
        let vh = (v1 - v0).max(1.0);
        let ix0 = (u0.max(0.0) as u32).min(src.width().saturating_sub(1));
        let iy0 = (v0.max(0.0) as u32).min(src.height().saturating_sub(1));
        let uw_i = (uw as u32).clamp(1, src.width() - ix0);
        let vh_i = (vh as u32).clamp(1, src.height() - iy0);
        let dw = (w.max(1.0) as u32).min(4096);
        let dh = (h.max(1.0) as u32).min(4096);
        let Some(mut dst) = tiny_skia::Pixmap::new(dw, dh) else { return };

        let opacity = g.alpha.clamp(0.0, 1.0);
        let cr = g.color[0] / 255.0;
        let cg = g.color[1] / 255.0;
        let cb = g.color[2] / 255.0;
        let tint_a = g.color[3] / 255.0; // WGSL: Mask 用它作文字 alpha，Color 用它作调制
        let is_mask = g.kind == GlyphKind::Mask;
        let src_data = src.data();
        let sstride = (src.width() * 4) as usize;
        let sx = uw_i as f32 / dw as f32;
        let sy = vh_i as f32 / dh as f32;
        for dy in 0..dh as usize {
            let fy = (dy as f32 * sy) as usize;
            let iy = (iy0 as usize + fy).min(src.height() as usize - 1);
            for dx in 0..dw as usize {
                let fx = (dx as f32 * sx) as usize;
                let ix = (ix0 as usize + fx).min(src.width() as usize - 1);
                let o = iy * sstride + ix * 4;
                let sr = src_data[o] as f32 / 255.0;
                let sg = src_data[o + 1] as f32 / 255.0;
                let sb = src_data[o + 2] as f32 / 255.0;
                let sa = src_data[o + 3] as f32 / 255.0; // 直通 alpha / coverage
                let (out_rgb, out_a) = if is_mask {
                    // cov=atlas.a；a=tint.a×cov×opacity；rgb=tint.rgb×a（预乘）
                    let a = tint_a * sa * opacity;
                    ([cr * a, cg * a, cb * a], a)
                } else {
                    // Color：atlas 直通 → rgb=rgb×a 预乘；再乘调制 tint.a 与 opacity
                    let a = sa * tint_a * opacity;
                    ([sr * sa * tint_a * opacity, sg * sa * tint_a * opacity,
                      sb * sa * tint_a * opacity], a)
                };
                let d = (dy * dw as usize + dx) * 4;
                let data = dst.data_mut();
                data[d] = (out_rgb[0].clamp(0.0, 1.0) * 255.0) as u8;
                data[d + 1] = (out_rgb[1].clamp(0.0, 1.0) * 255.0) as u8;
                data[d + 2] = (out_rgb[2].clamp(0.0, 1.0) * 255.0) as u8;
                data[d + 3] = (out_a.clamp(0.0, 1.0) * 255.0) as u8;
            }
        }
        let xf = if g.rotate != 0.0 {
            tiny_skia::Transform::from_rotate_at(g.rotate, x + w * 0.5, y + h * 0.5)
        } else {
            tiny_skia::Transform::identity()
        };
        pm.draw_pixmap(x as i32, y as i32, dst.as_ref(),
            &tiny_skia::PixmapPaint::default(), xf, None);
    }
}

/// 从源 Pixmap 截取整数像素窗口（预乘数据按行拷贝）。
fn window_pixmap(src: &tiny_skia::Pixmap, x: u32, y: u32, w: u32, h: u32) -> Option<tiny_skia::Pixmap> {
    let mut out = tiny_skia::Pixmap::new(w, h)?;
    let sstride = (src.width() * 4) as usize;
    let dstride = (w * 4) as usize;
    let data = src.data();
    for row in 0..h as usize {
        let s = (y as usize + row) * sstride + x as usize * 4;
        let d = row * dstride;
        out.data_mut()[d..d + dstride].copy_from_slice(&data[s..s + dstride]);
    }
    Some(out)
}

/// 等比压暗预乘 alpha（整体透明度）。
fn scale_alpha(pm: &mut tiny_skia::Pixmap, a: f32) {
    if a >= 1.0 {
        return;
    }
    let q = (a * 256.0) as u32;
    for px in pm.data_mut().chunks_exact_mut(4) {
        px[0] = (px[0] as u32 * q / 256) as u8;
        px[1] = (px[1] as u32 * q / 256) as u8;
        px[2] = (px[2] as u32 * q / 256) as u8;
        px[3] = (px[3] as u32 * q / 256) as u8;
    }
}

/// 圆角矩形路径（二次贝塞尔角近似，与旧 CPU 管线逐字相同——保证布局/
/// 视觉口径不变）。
pub fn round_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    round_rect_path_pow(x, y, w, h, r, 2.0)
}

/// 带圆角指数的圆角矩形路径。pow≈2 走原 quad_to（quarter circle，零回归）；
/// pow≈1.38 时用 cubic bezier 近似 Apple continuous corner（superellipse）。
/// cubic 控制点比例 k≈0.65（比圆的 0.5523 更饱满，逼近连续圆角曲线）。
pub fn round_rect_path_pow(x: f32, y: f32, w: f32, h: f32, r: f32, pow: f32) -> Option<tiny_skia::Path> {
    use tiny_skia::PathBuilder;
    let r = r.min(w / 2.0).min(h / 2.0);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    let continuous = pow > 1.01 && pow < 1.99;
    if continuous {
        let d = r * 0.65;
        pb.cubic_to(x + w - r + d, y, x + w, y + r - d, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.cubic_to(x + w, y + h - r + d, x + w - r + d, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.cubic_to(x + r - d, y + h, x, y + h - r + d, x, y + h - r);
        pb.line_to(x, y + r);
        pb.cubic_to(x, y + r - d, x + r - d, y, x + r, y);
    } else {
        pb.quad_to(x + w, y, x + w, y + r);
        pb.line_to(x + w, y + h - r);
        pb.quad_to(x + w, y + h, x + w - r, y + h);
        pb.line_to(x + r, y + h);
        pb.quad_to(x, y + h, x, y + h - r);
        pb.line_to(x, y + r);
        pb.quad_to(x, y, x + r, y);
    }
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GpuFrame;

    #[test]
    fn continuous_corner_path_generated() {
        // continuous（pow≈1.38）用 cubic 生成连续圆角 path；pow=2 走原 quad。
        // 两者都应生成非空 path 且能正常光栅化，证明两条分支都走通。
        let q = round_rect_path(0.0, 0.0, 40.0, 40.0, 10.0).unwrap();
        let c = round_rect_path_pow(0.0, 0.0, 40.0, 40.0, 10.0, 1.38).unwrap();
        assert!(!q.is_empty() && !c.is_empty());
        let mut b = CpuBackend::new();
        let mut fq = GpuFrame::new(40, 40, [0.0, 0.0, 0.0, 255.0]);
        fq.quad([0.0, 0.0, 40.0, 40.0], [0.0; 4], [255.0, 255.0, 255.0, 255.0], 10.0, 0.0);
        let mut fc = GpuFrame::new(40, 40, [0.0, 0.0, 0.0, 255.0]);
        fc.quad_ex([0.0, 0.0, 40.0, 40.0], [0.0; 4], [255.0, 255.0, 255.0, 255.0], 10.0, 0.0, 1.38);
        let pq = b.render(&fq);
        let pc = b.render(&fc);
        // 中心点两者都应为实心白。
        assert_eq!(pq.pixel(20, 20).unwrap().alpha(), 255);
        assert_eq!(pc.pixel(20, 20).unwrap().alpha(), 255);
    }

    #[test]
    fn solid_quad_pixel() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(8, 8, [0.0, 0.0, 0.0, 255.0]);
        f.quad([2.0, 2.0, 4.0, 4.0], [0.0, 0.0, 0.0, 0.0], [255.0, 0.0, 0.0, 255.0], 0.0, 0.0);
        let pm = b.render(&f);
        let px = pm.pixel(4, 4).unwrap();
        assert_eq!(px.red(), 255);
        assert_eq!(px.green(), 0);
        // 盒外是清屏色。
        let out = pm.pixel(0, 0).unwrap();
        assert_eq!(out.red(), 0);
    }

    #[test]
    fn rounded_corner_alpha_zero() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(8, 8, [0.0, 0.0, 0.0, 255.0]);
        // 8x8 全尺寸 radius=4 的圆角矩形：四角像素应透明。
        f.quad([0.0, 0.0, 8.0, 8.0], [0.0, 0.0, 0.0, 0.0], [255.0, 255.0, 255.0, 255.0], 4.0, 0.0);
        let pm = b.render(&f);
        let corner = pm.pixel(0, 0).unwrap();
        assert_eq!(corner.red(), 0, "圆角外像素应保持清屏色（黑）");
        let center = pm.pixel(4, 4).unwrap();
        assert_eq!(center.alpha(), 255);
    }

    #[test]
    fn vertical_gradient_css_zero_deg_bottom_is_first_stop() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(10, 100, [0.0, 0.0, 0.0, 255.0]);
        // CSS 0° = to top：stop0 在底部，stop1 在顶部（与 Go/Skia 端同口径）。
        f.gradient(
            [0.0, 0.0, 10.0, 100.0], [0.0, 0.0, 0.0, 0.0], 0.0,
            crate::Grad {
                dx: 0.0, dy: -1.0,
                stops: vec![
                    [0.0, 255.0, 0.0, 0.0, 255.0],
                    [1.0, 0.0, 0.0, 255.0, 255.0],
                ],
            },
        );
        let pm = b.render(&f);
        let bot = pm.pixel(5, 97).unwrap();
        assert!(bot.red() > 200, "底部应是 stop0（红）: {:?}", bot);
        let top = pm.pixel(5, 2).unwrap();
        assert!(top.blue() > 200, "顶部应是 stop1（蓝）: {:?}", top);
        let mid = pm.pixel(5, 50).unwrap();
        assert!(mid.red() > 100 && mid.blue() > 100, "中点应混出红蓝中间色: {:?}", mid);
    }

    #[test]
    fn border_band_leaves_interior() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(20, 20, [0.0, 0.0, 0.0, 255.0]);
        // 只画 2px 描边环：中心应保持清屏色。
        f.quad([2.0, 2.0, 16.0, 16.0], [0.0, 0.0, 0.0, 0.0], [0.0, 255.0, 0.0, 255.0], 0.0, 2.0);
        let pm = b.render(&f);
        let center = pm.pixel(10, 10).unwrap();
        assert_eq!(center.green(), 0, "描边环不应填充内部");
        let edge = pm.pixel(2, 10).unwrap();
        assert!(edge.green() > 100, "边框带应着色: {:?}", edge);
        let inner = pm.pixel(5, 10).unwrap();
        assert_eq!(inner.green(), 0, "描边内不应着色");
    }

    /// 回归：内侧描边在圆角弧线与直边的覆盖率应一致。
    /// 旧带心描边在 0.5px hairline 下圆角峰值是直边的 ~2×，形成角点亮斑。
    #[test]
    fn border_rounded_corner_matches_straight_edge() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(80, 80, [0.0, 0.0, 0.0, 255.0]);
        // 圆角按钮：radius=12, hairline=0.5，描边纯绿。
        f.quad([10.0, 10.0, 60.0, 60.0], [0.0, 0.0, 0.0, 0.0],
            [0.0, 255.0, 0.0, 255.0], 12.0, 0.5);
        let pm = b.render(&f);
        // 直边：顶边中段 (40, 10) 像素中心落在描边带内。
        let straight = pm.pixel(40, 10).unwrap().green() as f32;
        assert!(straight > 40.0, "直边应有描边: {}", straight);
        // 圆角弧线：沿 45° 对角线取弧上若干点，亮度不应超过直边的 1.4×。
        // 中心 (40,40)，圆角半径 12 → 弧心在 (22,22)，45° 方向 r=12 处约 (13.5,13.5)。
        let mut peak = 0u8;
        for &(px, py) in &[(13,13), (14,14), (15,15), (12,14), (14,12), (12,12), (16,16)] {
            let g = pm.pixel(px, py).unwrap().green();
            if g > peak { peak = g; }
        }
        assert!(
            (peak as f32) <= straight * 1.4,
            "圆角弧线峰值 {} 不应显著超过直边 {}（内侧描边应均匀）",
            peak, straight
        );
    }

    #[test]
    fn texture_window_and_alpha() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(16, 16, [0.0, 0.0, 0.0, 255.0]);
        // 源纹理 8x8 全红（预乘），UV 窗口取右下 4x4 绘到 4x4 区域。
        let mut data = vec![0u8; 8 * 8 * 4];
        for px in data.chunks_mut(4) {
            px.copy_from_slice(&[255, 0, 0, 255]);
        }
        f.uploads.push(crate::TexUpload {
            id: 1, key: 1, w: 8, h: 8,
            data: std::sync::Arc::new(data),
            premul: true,
        });
        f.tex([4.0, 4.0, 4.0, 4.0], [0.0, 0.0, 0.0, 0.0], 1, [4.0, 4.0, 8.0, 8.0], 0.0, 1.0);
        let pm = b.render(&f);
        let p1 = pm.pixel(6, 6).unwrap();
        assert_eq!(p1.red(), 255, "UV 窗口内应采样到红: {:?}", p1);
        let p0 = pm.pixel(0, 0).unwrap();
        assert_eq!(p0.red(), 0, "目标区外应保持清屏色");
    }

    #[test]
    fn texture_upload_dedup_by_key() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(4, 4, [0.0; 4]);
        let data = vec![255u8; 4 * 4 * 4];
        f.uploads.push(crate::TexUpload {
            id: 5, key: 42, w: 4, h: 4,
            data: std::sync::Arc::new(data.clone()),
            premul: true,
        });
        f.uploads.push(crate::TexUpload {
            id: 5, key: 42, w: 4, h: 4,
            data: std::sync::Arc::new(data),
            premul: true,
        });
        // 同 key 重复上传应命中缓存不重建（间接验证：渲染仍正确）。
        f.tex([0.0, 0.0, 4.0, 4.0], [0.0, 0.0, 0.0, 0.0], 5, [0.0, 0.0, 4.0, 4.0], 0.0, 1.0);
        let pm = b.render(&f);
        assert_eq!(pm.pixel(1, 1).unwrap().red(), 255);
        assert!(b.textures.contains_key(&5));
    }

    #[test]
    fn texture_alpha_fades() {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(4, 4, [0.0, 0.0, 0.0, 255.0]);
        let data = vec![255u8; 4 * 4 * 4];
        f.uploads.push(crate::TexUpload {
            id: 9, key: 1, w: 4, h: 4,
            data: std::sync::Arc::new(data),
            premul: true,
        });
        f.tex([0.0, 0.0, 4.0, 4.0], [0.0, 0.0, 0.0, 0.0], 9, [0.0, 0.0, 4.0, 4.0], 0.0, 0.5);
        let pm = b.render(&f);
        // 预乘红 alpha=0.5：屏幕上红 ≈ 128（gamma 空间直接缩放）。
        let p = pm.pixel(2, 2).unwrap();
        assert!((110..=145).contains(&p.red()), "半透明红应≈128: {:?}", p);
    }

    // ---------- 图层缓存 PoC ----------
    // 场景：N 个静态卡片 + 1 个 blink 光标（alpha 每帧变化）。
    // 路径 A（全量）：每帧 clear + N quad + 光标 quad。
    // 路径 B（缓存合成）：把 N quad 预渲染成一张离线纹理，缓存；每帧
    //   clear + 1 tex（整张静态层）+ 光标 quad。纹理按 (id,key) 去重，
    //   静态层只上传一次，后续帧零上传。
    // 两条路径像素必须一致——证明"缓存静态层 + 只重绘脏区"语义等价。

    const POC_W: u32 = 320;
    const POC_H: u32 = 240;

    /// N 个静态卡片（固定颜色/位置，可复现）。
    fn static_cards(n: usize) -> Vec<[f32; 4]> {
        (0..n)
            .map(|i| {
                let x = (i % 16) as f32 * 20.0;
                let y = (i / 16) as f32 * 20.0;
                [x, y, 18.0, 18.0]
            })
            .collect()
    }

    fn card_color(i: usize) -> [f32; 4] {
        let v = 40.0 + (i % 12) as f32 * 15.0;
        [v, v, 255.0, 255.0]
    }

    /// 路径 A：全量重绘。返回画布像素。
    fn poc_full_redraw(cards: &[[f32; 4]], cursor_alpha: f32) -> Vec<u8> {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(POC_W, POC_H, [240.0, 240.0, 240.0, 255.0]);
        for (i, r) in cards.iter().enumerate() {
            f.quad(*r, [0.0, 0.0, POC_W as f32, POC_H as f32], card_color(i), 0.0, 0.0);
        }
        f.quad([4.0, 4.0, 6.0, 14.0], [0.0, 0.0, POC_W as f32, POC_H as f32],
            [255.0, 0.0, 0.0, 255.0 * cursor_alpha], 0.0, 0.0);
        b.render(&f).data().to_vec()
    }

    /// 首帧烘焙静态层（不含光标）为 RGBA 像素。
    fn poc_bake_static(cards: &[[f32; 4]]) -> Vec<u8> {
        let mut b = CpuBackend::new();
        let mut f = GpuFrame::new(POC_W, POC_H, [240.0, 240.0, 240.0, 255.0]);
        for (i, r) in cards.iter().enumerate() {
            f.quad(*r, [0.0, 0.0, POC_W as f32, POC_H as f32], card_color(i), 0.0, 0.0);
        }
        b.render(&f).data().to_vec()
    }

    /// 路径 B：静态层纹理缓存，每帧只贴纹理 + 重绘光标。backend 跨帧复用。
    fn poc_cached_composite(backend: &mut CpuBackend, baked: &[u8], cursor_alpha: f32) -> Vec<u8> {
        let mut f = GpuFrame::new(POC_W, POC_H, [240.0, 240.0, 240.0, 255.0]);
        f.uploads.push(crate::TexUpload {
            id: 1000, key: 1, w: POC_W, h: POC_H,
            data: std::sync::Arc::new(baked.to_vec()),
            premul: true,
        });
        f.tex([0.0, 0.0, POC_W as f32, POC_H as f32], [0.0, 0.0, POC_W as f32, POC_H as f32],
            1000, [0.0, 0.0, POC_W as f32, POC_H as f32], 0.0, 1.0);
        f.quad([4.0, 4.0, 6.0, 14.0], [0.0, 0.0, POC_W as f32, POC_H as f32],
            [255.0, 0.0, 0.0, 255.0 * cursor_alpha], 0.0, 0.0);
        backend.render(&f).data().to_vec()
    }

    /// 契约：缓存合成与全量重绘像素逐字节一致（多个 alpha 采样点）。
    #[test]
    fn layer_cache_pixels_match_full_redraw() {
        let cards = static_cards(200);
        let baked = poc_bake_static(&cards);
        let mut cached = CpuBackend::new();
        for alpha in [0.0f32, 0.3, 0.6, 1.0] {
            let a = poc_full_redraw(&cards, alpha);
            let b = poc_cached_composite(&mut cached, &baked, alpha);
            assert_eq!(a, b, "alpha={} 时缓存合成与全量重绘像素不一致", alpha);
        }
    }

    /// release 基准：全量重绘 vs 缓存合成，每帧 CPU 成本（真实 tiny-skia 光栅）。
    /// cargo test --release --no-default-features --features cpu --lib layer_cache_bench -- --ignored --nocapture
    #[test]
    #[ignore = "release benchmark"]
    fn layer_cache_bench() {
        use std::time::Instant;
        let cards = static_cards(200);
        let baked = poc_bake_static(&cards);
        let n = 400;

        let t = Instant::now();
        for i in 0..n {
            let a = poc_full_redraw(&cards, (i % 10) as f32 / 10.0);
            std::hint::black_box(&a);
        }
        let full = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        let mut cached = CpuBackend::new();
        // 预热纹理缓存
        let _ = poc_cached_composite(&mut cached, &baked, 0.5);
        let t = Instant::now();
        for i in 0..n {
            let b = poc_cached_composite(&mut cached, &baked, (i % 10) as f32 / 10.0);
            std::hint::black_box(&b);
        }
        let layer = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        // 隔离 paint_tex 纯成本：只贴静态层纹理，不重绘光标。
        // 用于判断"缓存合成变慢"是 paint_tex 实现缺陷还是全屏合成的本质成本。
        let mut tex_only = GpuFrame::new(POC_W, POC_H, [240.0, 240.0, 240.0, 255.0]);
        tex_only.uploads.push(crate::TexUpload {
            id: 1000, key: 1, w: POC_W, h: POC_H,
            data: std::sync::Arc::new(baked.clone()), premul: true,
        });
        tex_only.tex([0.0, 0.0, POC_W as f32, POC_H as f32],
            [0.0, 0.0, POC_W as f32, POC_H as f32], 1000,
            [0.0, 0.0, POC_W as f32, POC_H as f32], 0.0, 1.0);
        let mut tex_b = CpuBackend::new();
        let _ = tex_b.render(&tex_only); // 预热纹理缓存
        let t = Instant::now();
        for _ in 0..n {
            let px = tex_b.render(&tex_only);
            std::hint::black_box(&px);
        }
        let tex_us = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        // 对照：假设 paint_tex 对「全屏/无缩放/无圆角/alpha=1」走快路径
        // （直接一次 draw_pixmap，跳过临时画布+逐像素 alpha），图层合成的真实成本。
        use tiny_skia::{Color, Pixmap, PixmapPaint, Transform};
        let fast_layer = Pixmap::from_vec(baked.clone(), tiny_skia::IntSize::from_wh(POC_W, POC_H).unwrap()).unwrap();
        let t = Instant::now();
        for _ in 0..n {
            let mut pm = Pixmap::new(POC_W, POC_H).unwrap();
            pm.fill(Color::from_rgba8(240, 240, 240, 255));
            pm.draw_pixmap(0, 0, fast_layer.as_ref(),
                &PixmapPaint::default(), Transform::identity(), None);
            std::hint::black_box(&pm);
        }
        let fast_blit_us = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        // 加上光标的成本（≈ full - 200 quad 静态层；用 tex-only 差值近似此处忽略）
        let fast_composite_est = fast_blit_us + (layer - tex_us);

        println!(
            "BENCH layer cache (200 static cards + 1 blink cursor, {}x{}): \
             full {:.2} us/frame, cached-composite(current paint_tex) {:.2} us/frame ({:.2}x); \
             tex-only blit {:.2} us; fast-path blit {:.2} us => est composite {:.2} us ({:.2}x) \
             (sink baked={})",
            POC_W, POC_H, full, layer, full / layer, tex_us, fast_blit_us,
            fast_composite_est, full / fast_composite_est, baked.len()
        );
        assert!(full > 0.0 && layer > 0.0 && tex_us > 0.0);
    }
}
