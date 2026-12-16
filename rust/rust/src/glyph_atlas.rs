//! 真实字形栅格化 + 字形 Atlas（glyphon 替换 · 阶段 B.2）。
//!
//! 职责边界（严格遵循用户架构约束）：
//!   - 本模块是**数据准备层**，只产出 CPU 侧 RGBA 位图 + 图集布局，
//!     不持有 wgpu device、不绑定 glyphon、不直接画任何东西。
//!   - 栅格化用 `cosmic_text::SwashCache`（内部 swash 0.2.10）——与 glyphon 0.12
//!     完全同款，保证 mask/color 位图口径像素级一致。
//!   - 产出经 `gx_gpu::TexUpload`（atlas 纹理）+ `gx_gpu::Prim::Glyph`（每字形）
//!     注入统一绘制序列，由 QuadGpu 的 tex 管线执行——**不新增任何 GPU pipeline**。
//!
//! 两层缓存（对应用户 §6.2）：
//!   - Glyph Atlas Cache：key = `cosmic_text::CacheKey`（font_id/glyph_id/
//!     font_size_bits/x_bin/y_bin/font_weight/flags），已含字体/字形/缩放/
//!     变体/亚像素/栅格化参数——同字符不同字体/字号/DPI 不误复用。
//!   - Text Layout Cache：`LayoutCache`（key = 文本+字号+字重+宽度+字体集版本）
//!     由适配层（glyph_layout）持有，见同模块 `LayoutShapeCache`。
//!
//! Atlas 口径（与 B.1 shader / glyphon 对齐）：
//!   - Mask atlas：RGBA8，A 通道存直通 coverage（premul=false），RGB 无意义。
//!     shader Mask 分支用 `c.a` 作 coverage，输出 `rgb=tint.rgb×a`。
//!   - Color atlas：RGBA8，存 swash 栅格化的直通 RGBA（premul=false）；
//!     shader Color 分支 `premul<0.5` 时 `rgb*=a` 转预乘，对齐 Gox blend state。
//!   - 双 atlas 独立纹理（不同 atlas_id），与 glyphon 双 atlas 同构，但复用
//!     Gox 现成 TexUpload/sync_textures 上传通道与 draw_range 合批。
//!
//! LRU / 扩容：
//!   - `trim(stale_frames)` 驱逐连续 N 帧未被引用的字形（参考 glyphon `atlas.trim`）；
//!   - shelf packer 分配失败时 atlas 尺寸翻倍、重建并 re-blit 全部存活字形，
//!     同时 bump revision 触发整张纹理重传（key 变更）。

use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::{CacheKey, FontSystem, SwashCache, SwashContent};
use gx_gpu::{GlyphKind, TexUpload};

/// 图集初始边长（像素）。真实文字量大时按 `grow()` 翻倍扩容。
const ATLAS_INIT: u32 = 256;
/// 图集最大边长（防御性上限；超过则放弃栅格化该字形而非无限扩容）。
const ATLAS_MAX: u32 = 4096;
/// 字形之间的间隔像素，避免线性采样时相邻字形边缘串色。
const GUTTER: u32 = 1;

/// 一个已缓存字形的图集条目。
#[derive(Debug, Clone)]
struct AtlasEntry {
    /// 图集内像素矩形 [x, y, w, h]（含字形有效区）。
    rect: [u32; 4],
    /// swash placement：相对笔尖左上角的 (left, top) 偏移。
    left: i16,
    top: i16,
    /// 采样语义。
    kind: GlyphKind,
    /// 最近被引用的帧号（LRU）。
    last_frame: u64,
}

/// 单张图集页：一份 RGBA8 位图 + shelf packer + 字形缓存。
#[derive(Debug)]
struct AtlasPage {
    id: u32,
    w: u32,
    h: u32,
    /// RGBA8 直通数据（mask: RGB 任意/A=coverage；color: swash RGBA）。
    pixels: Vec<u8>,
    /// shelf packer 游标。
    cursor_x: u32,
    cursor_y: u32,
    shelf_h: u32,
    /// 缓存条目。
    entries: HashMap<CacheKey, AtlasEntry>,
    /// 内容版本号：任何 blit / 扩容后 +1，作为 TexUpload.key 触发重传。
    revision: u64,
    /// 本页采样语义（用于构造 Glyph 时确定 kind；color/mask 页各一）。
    kind: GlyphKind,
}

impl AtlasPage {
    fn new(id: u32, kind: GlyphKind) -> Self {
        let w = ATLAS_INIT;
        let h = ATLAS_INIT;
        AtlasPage {
            id, w, h,
            pixels: vec![0u8; (w * h * 4) as usize],
            cursor_x: 0, cursor_y: 0, shelf_h: 0,
            entries: HashMap::new(),
            revision: 0,
            kind,
        }
    }

    /// shelf packer：尝试为 (w,h) 分配图集位置，失败返回 None（调用方触发 grow）。
    fn allocate(&mut self, w: u32, h: u32) -> Option<[u32; 4]> {
        let pw = w + GUTTER;
        let ph = h + GUTTER;
        if pw > self.w || ph > self.h {
            return None;
        }
        if self.cursor_x + pw > self.w {
            // 换行：y 推进当前 shelf 高度。
            self.cursor_x = 0;
            self.cursor_y += self.shelf_h;
            self.shelf_h = 0;
        }
        if self.cursor_y + ph > self.h {
            return None;
        }
        let rect = [self.cursor_x, self.cursor_y, w, h];
        self.cursor_x += pw;
        self.shelf_h = self.shelf_h.max(ph);
        Some(rect)
    }

    /// 把字形位图 blit 到图集 rect。
    /// Mask：data 是单通道 coverage（len=w*h），写 A 通道、RGB=255。
    /// Color：data 是 RGBA（len=w*h*4），原样写入。
    fn blit(&mut self, rect: [u32; 4], data: &[u8], kind: GlyphKind) {
        let [x, y, w, h] = rect;
        let channels = if kind == GlyphKind::Mask { 1 } else { 4 };
        for row in 0..h as usize {
            for col in 0..w as usize {
                let dst = (((y as usize + row) * self.w as usize) + (x as usize + col)) * 4;
                let src = (row * w as usize + col) * channels;
                match kind {
                    GlyphKind::Mask => {
                        let cov = data.get(src).copied().unwrap_or(0);
                        self.pixels[dst] = 255;
                        self.pixels[dst + 1] = 255;
                        self.pixels[dst + 2] = 255;
                        self.pixels[dst + 3] = cov;
                    }
                    GlyphKind::Color => {
                        let r = data.get(src).copied().unwrap_or(0);
                        let g = data.get(src + 1).copied().unwrap_or(0);
                        let b = data.get(src + 2).copied().unwrap_or(0);
                        let a = data.get(src + 3).copied().unwrap_or(0);
                        self.pixels[dst] = r;
                        self.pixels[dst + 1] = g;
                        self.pixels[dst + 2] = b;
                        self.pixels[dst + 3] = a;
                    }
                }
            }
        }
    }

    /// 扩容：边长翻倍，重建位图并 re-blit 所有存活字形（按旧 rect 原位拷贝）。
    /// 返回 false 表示已达上限。
    fn grow(&mut self) -> bool {
        if self.w >= ATLAS_MAX {
            return false;
        }
        let nw = self.w * 2;
        let nh = self.h * 2;
        let mut pixels = vec![0u8; (nw * nh * 4) as usize];
        // 逐条 re-blit：从旧位图源矩形拷到新位图同坐标。
        for entry in self.entries.values() {
            let [x, y, w, h] = entry.rect;
            let channels = if entry.kind == GlyphKind::Mask { 1 } else { 4 };
            for row in 0..h as usize {
                for col in 0..w as usize {
                    let old = (((y as usize + row) * self.w as usize) + (x as usize + col)) * 4;
                    let new = (((y as usize + row) * nw as usize) + (x as usize + col)) * 4;
                    if entry.kind == GlyphKind::Mask {
                        // 旧图集存的是 RGBA（RGB=255,A=cov）；重取 A 通道再写回。
                        let cov = self.pixels[old + 3];
                        pixels[new] = 255;
                        pixels[new + 1] = 255;
                        pixels[new + 2] = 255;
                        pixels[new + 3] = cov;
                    } else {
                        pixels[new..new + 4].copy_from_slice(&self.pixels[old..old + 4]);
                    }
                }
            }
            let _ = channels; // 明确通道口径已在分支内处理。
        }
        self.w = nw;
        self.h = nh;
        self.pixels = pixels;
        // shelf 游标保持不变：所有旧字形原位 re-blit，新字形从原游标继续分配。
        // 若在此重置 cursor_y=shelf_h，会覆盖 y>shelf_h 的旧字形（曾导致 coverage 丢失）。
        self.revision += 1;
        true
    }

    /// LRU 驱逐：`frame - last_frame > stale_frames` 的条目移除。
    fn trim(&mut self, frame: u64, stale_frames: u64) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, e| frame.saturating_sub(e.last_frame) <= stale_frames);
        before - self.entries.len()
    }

    fn as_upload(&self, key: u64) -> TexUpload {
        TexUpload {
            id: self.id,
            key,
            w: self.w,
            h: self.h,
            data: Arc::new(self.pixels.clone()),
            // 两张图集都是直通 alpha（mask 的 A=coverage，color 的 A=swash alpha）。
            premul: false,
        }
    }
}

/// 一次栅格化结果的放置信息，供适配层构造 `Prim::Glyph`。
#[derive(Debug, Clone)]
pub struct GlyphPlacement {
    /// 字形所在图集纹理 id。
    pub atlas_id: u32,
    /// 图集内采样窗口 [u0, v0, u1, v1]（像素坐标）。
    pub uv: [f32; 4],
    /// 采样语义。
    pub kind: GlyphKind,
    /// swash placement 偏移 (left, top)：字形位图相对笔尖左上角。
    pub left: i16,
    pub top: i16,
    /// 位图像素宽高。
    pub width: u16,
    pub height: u16,
}

/// 真实字形栅格器 + 双图集。非 `Send/Sync`（SwashCache 含 ScaleContext），
/// 由渲染线程独占——与 glyphon SwashCache 的使用方式一致。
pub struct GlyphAtlas {
    mask: AtlasPage,
    color: AtlasPage,
    /// 帧计数（LRU 时钟）。
    frame: u64,
    /// 上次导出 uploads 时两页的 revision（避免内容未变重复上传）。
    uploaded_mask_rev: u64,
    uploaded_color_rev: u64,
}

impl GlyphAtlas {
    /// `mask_id`/`color_id` 由调用方分配（须与场景图片纹理 id 不冲突）。
    pub fn new(mask_id: u32, color_id: u32) -> Self {
        GlyphAtlas {
            mask: AtlasPage::new(mask_id, GlyphKind::Mask),
            color: AtlasPage::new(color_id, GlyphKind::Color),
            frame: 0,
            uploaded_mask_rev: u64::MAX,
            uploaded_color_rev: u64::MAX,
        }
    }

    /// 推进一帧时钟。 Called once per frame before rasterizing that frame's glyphs.
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// 驱逐连续 `stale_frames` 帧未被引用的字形，返回 (mask 驱逐数, color 驱逐数)。
    pub fn trim(&mut self, stale_frames: u64) -> (usize, usize) {
        let m = self.mask.trim(self.frame, stale_frames);
        let c = self.color.trim(self.frame, stale_frames);
        (m, c)
    }

    /// 取（或栅格化并缓存）一个字形。返回 `None` 表示空白字形（如空格：宽高为 0）
    /// 或字体中不存在该 glyph——与 glyphon `SkipRasterization` 一致，不生成图元。
    pub fn get_or_insert(
        &mut self,
        font_system: &mut FontSystem,
        swash: &mut SwashCache,
        ck: CacheKey,
    ) -> Option<GlyphPlacement> {
        // 1) 命中任一图集缓存。先取 id 再改条目，避免同时 &mut entry 与 &page。
        if self.mask.entries.contains_key(&ck) {
            let id = self.mask.id;
            let e = self.mask.entries.get_mut(&ck).unwrap();
            e.last_frame = self.frame;
            return Some(Self::placement(id, e));
        }
        if self.color.entries.contains_key(&ck) {
            let id = self.color.id;
            let e = self.color.entries.get_mut(&ck).unwrap();
            e.last_frame = self.frame;
            return Some(Self::placement(id, e));
        }

        // 2) cache miss：用 cosmic-text SwashCache 栅格化真实字形。
        // get_image_uncached 返回 owned Image，避免与后续 atlas &mut 借用冲突。
        let image = swash.get_image_uncached(font_system, ck)?;
        let w = image.placement.width as u32;
        let h = image.placement.height as u32;
        if w == 0 || h == 0 {
            return None; // 空白字形。
        }
        let kind = match image.content {
            SwashContent::Color => GlyphKind::Color,
            SwashContent::Mask | SwashContent::SubpixelMask => GlyphKind::Mask,
        };

        // 3) 分配图集空间，必要时扩容重试。
        let rect = loop {
            let page = if kind == GlyphKind::Mask { &mut self.mask } else { &mut self.color };
            if let Some(r) = page.allocate(w, h) {
                break r;
            }
            let grew = if kind == GlyphKind::Mask {
                self.mask.grow()
            } else {
                self.color.grow()
            };
            if !grew {
                return None; // 图集满，放弃该字形（不 panic，保护主线程）。
            }
        };

        // 4) blit 位图 + 记录缓存。
        let page = if kind == GlyphKind::Mask { &mut self.mask } else { &mut self.color };
        page.blit(rect, &image.data, kind);
        page.revision += 1;
        page.entries.insert(ck, AtlasEntry {
            rect,
            left: image.placement.left as i16,
            top: image.placement.top as i16,
            kind,
            last_frame: self.frame,
        });
        let atlas_id = page.id;
        let entry = page.entries.get(&ck).unwrap();
        Some(Self::placement(atlas_id, entry))
    }

    fn placement(atlas_id: u32, e: &AtlasEntry) -> GlyphPlacement {
        let [x, y, w, h] = e.rect;
        GlyphPlacement {
            atlas_id,
            uv: [x as f32, y as f32, (x + w) as f32, (y + h) as f32],
            kind: e.kind,
            left: e.left,
            top: e.top,
            width: w as u16,
            height: h as u16,
        }
    }

    /// 导出自上次调用以来内容变化的图集纹理（key=revision 去重，内容未变返回空）。
    /// 调用方把结果 push 进 `GpuFrame.uploads`。
    pub fn take_uploads(&mut self) -> Vec<TexUpload> {
        let mut out = Vec::new();
        if self.mask.revision != self.uploaded_mask_rev {
            out.push(self.mask.as_upload(self.mask.revision));
            self.uploaded_mask_rev = self.mask.revision;
        }
        if self.color.revision != self.uploaded_color_rev {
            out.push(self.color.as_upload(self.color.revision));
            self.uploaded_color_rev = self.color.revision;
        }
        out
    }

    /// 调试/测试用：当前缓存的字形总数 (mask, color)。
    pub fn cache_len(&self) -> (usize, usize) {
        (self.mask.entries.len(), self.color.entries.len())
    }

    /// 调试/测试用：图集边长 (mask, color)。
    pub fn atlas_size(&self) -> ((u32, u32), (u32, u32)) {
        ((self.mask.w, self.mask.h), (self.color.w, self.color.h))
    }

    /// 调试/测试用：读取 mask 图集某像素 RGBA（用于 coverage 断言）。
    pub fn mask_pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * self.mask.w + x) * 4) as usize;
        [
            self.mask.pixels[o],
            self.mask.pixels[o + 1],
            self.mask.pixels[o + 2],
            self.mask.pixels[o + 3],
        ]
    }
}

// ---------------------------------------------------------------------------
// Text Layout Cache（两层缓存的上层）：key = 文本+字号+字重+宽度+字体集版本。
// 只缓存 shaping 结果（字形序列 + 位置），栅格化仍走 GlyphAtlas。
// ---------------------------------------------------------------------------

/// 文本布局缓存 key。所有影响 shaping 的因素都入 key，避免误复用。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LayoutKey {
    pub text: String,
    /// font size bits（f32::to_bits），含 DPI 缩放后的物理字号。
    pub font_size_bits: u32,
    pub weight: u16,
    /// 可用宽度 bits；None=无换行约束。
    pub width_bits: Option<u32>,
    /// 字体集版本（字体增删/替换时 bump，避免旧布局命中）。
    pub fontset_version: u64,
}

/// 单个已放置字形（shaping 输出）。
#[derive(Debug, Clone)]
pub struct ShapedGlyph {
    pub cache_key: CacheKey,
    /// 相对行/文本起点的像素偏移（笔尖左上角）。
    pub x: f32,
    pub y: f32,
    /// 文字颜色 RGBA 0..255。
    pub color: [f32; 4],
}

/// 文本布局缓存：内容未变的 TextDraw 每帧直接命中，跳过 shaping。
#[derive(Default)]
pub struct LayoutShapeCache {
    entries: HashMap<LayoutKey, Arc<Vec<ShapedGlyph>>>,
    hits: u64,
    misses: u64,
}

impl LayoutShapeCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// 命中返回缓存的形状；未命中调用 `shape` 计算并缓存。
    pub fn get_or_shape(
        &mut self,
        key: LayoutKey,
        shape: impl FnOnce() -> Vec<ShapedGlyph>,
    ) -> Arc<Vec<ShapedGlyph>> {
        if let Some(v) = self.entries.get(&key) {
            self.hits += 1;
            return v.clone();
        }
        self.misses += 1;
        let v = Arc::new(shape());
        self.entries.insert(key, v.clone());
        v
    }

    /// 清空缓存（字体集版本变化时调用）。
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn stats(&self) -> (u64, u64) {
        (self.hits, self.misses)
    }
}

// ---------------------------------------------------------------------------
// 适配层：cosmic-text shaping 输出 → Prim::Glyph（阶段 B.2，独立、不接主路径）。
//
// 设计约束（用户第 4 条 + §6.5）：
//   - 字形必须进入 Prim 顺序，由 draw_range 按连续兼容批次合批；**不生成独立
//     TextDraw 旁路**，不跨过 Quad/Tex 为字形合批。
//   - 本层只产出 `GlyphBatch`（atlas 上传 + 有序 Prim::Glyph 列表），由调用方
//     按 PaintCommand 的车顺序 splice 进 GpuFrame.prims 的对应位置。本阶段
//     以离屏集成测试验证（不修改 render.rs 的 glyphon 主路径），保持 40 golden 零回归。
// ---------------------------------------------------------------------------

use gx_gpu::{GpuFrame, Prim};

/// 适配层产出：一批有序字形图元 + 它们依赖的 atlas 上传。
/// 调用方把 `prims` 按序插入 `GpuFrame.prims` 的目标位置，把 `uploads` 合入
/// `GpuFrame.uploads`——字形因此进入统一绘制序列，与 Quad/Tex 自然交错。
#[derive(Debug, Default)]
pub struct GlyphBatch {
    /// atlas 纹理上传（内容变化才有）。
    pub uploads: Vec<TexUpload>,
    /// 按 shaping 文档序排列的字形图元。
    pub prims: Vec<Prim>,
}

/// 文本绘制请求（适配层输入）。
#[derive(Debug, Clone)]
pub struct TextDraw {
    pub text: String,
    /// 文本起点（物理像素，左上角）。
    pub origin: [f32; 2],
    /// 物理字号（已含 DPI 缩放）。
    pub font_size: f32,
    pub weight: u16,
    /// 文字颜色 RGBA 0..255。cosmic-text glyph 的 color_opt 覆盖此项。
    pub color: [f32; 4],
    /// 可用宽度（物理像素）；None=不换行。
    pub max_width: Option<f32>,
    /// 祖先 overflow 裁剪 [x,y,w,h]；w<=0 表示无裁剪。
    pub clip: [f32; 4],
    /// 整体透明度 0..1。
    pub alpha: f32,
    /// transform:rotate 角度（度）。
    pub rotate: f32,
    /// 字体集版本（触发 layout cache 失效）。
    pub fontset_version: u64,
}

/// 把一段文本 shaping + 栅格化 + 组装成有序 `GlyphBatch`。
/// `layout_cache` 命中时跳过 shaping（两层缓存的上层）。
pub fn shape_text_to_batch(
    font_system: &mut FontSystem,
    swash: &mut SwashCache,
    atlas: &mut GlyphAtlas,
    layout_cache: &mut LayoutShapeCache,
    draw: &TextDraw,
) -> GlyphBatch {
    let key = LayoutKey {
        text: draw.text.clone(),
        font_size_bits: draw.font_size.to_bits(),
        weight: draw.weight,
        width_bits: draw.max_width.map(f32::to_bits),
        fontset_version: draw.fontset_version,
    };
    let origin = draw.origin;
    let default_color = draw.color;
    let shaped = layout_cache.get_or_shape(key, || {
        shape_glyphs(font_system, &draw.text, draw.font_size, draw.weight,
            draw.max_width, origin, default_color)
    });

    atlas.begin_frame();
    let mut batch = GlyphBatch::default();
    for sg in shaped.iter() {
        let Some(place) = atlas.get_or_insert(font_system, swash, sg.cache_key) else {
            continue; // 空白字形/字体缺字：不生成图元（glyphon SkipRasterization 同口径）。
        };
        // 屏幕矩形 = 笔尖位置 + swash placement 偏移；宽高取位图有效区。
        let rect = [
            sg.x + place.left as f32,
            sg.y + place.top as f32,
            place.width as f32,
            place.height as f32,
        ];
        batch.prims.push(Prim::Glyph(gx_gpu::Glyph {
            rect,
            clip: draw.clip,
            atlas_id: place.atlas_id,
            uv: place.uv,
            color: sg.color,
            alpha: draw.alpha,
            rotate: draw.rotate,
            corner_pow: 2.0,
            kind: place.kind,
        }));
    }
    batch.uploads = atlas.take_uploads();
    batch
}

/// 把一批字形图元按指定插入点 splice 进 GpuFrame，并合入 atlas 上传。
/// `insert_at` 是字形在 `frame.prims` 中的位置（PaintCommand 顺序由调用方决定）。
pub fn splice_batch_into_frame(frame: &mut GpuFrame, batch: GlyphBatch, insert_at: usize) {
    let at = insert_at.min(frame.prims.len());
    for (i, prim) in batch.prims.into_iter().enumerate() {
        frame.prims.insert(at + i, prim);
    }
    frame.uploads.extend(batch.uploads);
}

/// 内部：用 cosmic-text Buffer 做真实 shaping，产出带屏幕位置的 ShapedGlyph。
fn shape_glyphs(
    font_system: &mut FontSystem,
    text: &str,
    font_size: f32,
    weight: u16,
    max_width: Option<f32>,
    origin: [f32; 2],
    default_color: [f32; 4],
) -> Vec<ShapedGlyph> {
    use cosmic_text::{Attrs, Buffer, Metrics, Shaping, Weight};
    let mut buf = Buffer::new(font_system, Metrics::new(font_size, font_size * 1.2));
    if let Some(w) = max_width {
        buf.set_size(Some(w), None);
    }
    let attrs = Attrs::new().weight(Weight(weight));
    buf.set_text(text, &attrs, Shaping::Advanced, None);
    buf.shape_until_scroll(font_system, false);
    let mut out = Vec::new();
    for run in buf.layout_runs() {
        for g in run.glyphs.iter() {
            let phys = g.physical((0.0, 0.0), 1.0);
            let color: [f32; 4] = g.color_opt.map(|c| {
                let rgb = c.0;
                [((rgb >> 16) & 0xff) as f32, ((rgb >> 8) & 0xff) as f32,
                 (rgb & 0xff) as f32, ((rgb >> 24) & 0xff) as f32]
            }).unwrap_or(default_color);
            out.push(ShapedGlyph {
                cache_key: phys.cache_key,
                x: origin[0] + phys.x as f32,
                y: origin[1] + phys.y as f32,
                color,
            });
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 单元测试：真实字体栅格化 + atlas 语义 + LRU + 扩容 + 布局缓存。
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::{Attrs, Buffer, Metrics, Shaping};

    fn font_system() -> FontSystem {
        let mut fs = FontSystem::new();
        // 精简 CI 兜底：显式加载已知存在的 DejaVu/Noto。
        for p in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        ] {
            let _ = fs.db_mut().load_font_file(p);
        }
        fs
    }

    /// 从真实文本 shaping 得到字形 cache_key 序列（走商业级 shaping/Bidi/fallback）。
    fn shape_keys(fs: &mut FontSystem, text: &str, size: f32) -> Vec<CacheKey> {
        let mut buf = Buffer::new(fs, Metrics::new(size, size * 1.2));
        buf.set_text(text, &Attrs::new(), Shaping::Advanced, None);
        buf.shape_until_scroll(fs, false);
        let mut keys = Vec::new();
        for run in buf.layout_runs() {
            for g in run.glyphs.iter() {
                // physical() 生成带亚像素 bin 的 CacheKey（与 glyphon 同款）。
                keys.push(g.physical((0.0, 0.0), 1.0).cache_key);
            }
        }
        keys
    }

    #[test]
    fn rasterizes_real_glyphs_with_nonzero_coverage() {
        let mut fs = font_system();
        let mut swash = SwashCache::new();
        let mut atlas = GlyphAtlas::new(1000, 1001);
        atlas.begin_frame();
        let keys = shape_keys(&mut fs, "Hello Gox 文字", 32.0);
        assert!(keys.len() >= 10, "shaping 应产出多个真实字形");

        let mut placed = 0;
        for ck in keys {
            if let Some(p) = atlas.get_or_insert(&mut fs, &mut swash, ck) {
                placed += 1;
                assert!(p.width > 0 && p.height > 0);
                // mask 字形：图集内至少有一个非透明 coverage 像素。
                if p.kind == GlyphKind::Mask {
                    let x = p.uv[0] as u32;
                    let y = p.uv[1] as u32;
                    let mut any_cov = false;
                    for dy in 0..p.height as u32 {
                        for dx in 0..p.width as u32 {
                            if atlas.mask_pixel(x + dx, y + dy)[3] > 0 {
                                any_cov = true;
                            }
                        }
                    }
                    assert!(any_cov, "真实字形 coverage 不应全零");
                }
            }
        }
        assert!(placed >= 8, "大部分字形应成功栅格化并缓存");
        assert!(atlas.cache_len().0 >= 8, "mask 缓存应积累真实字形");
        let uploads = atlas.take_uploads();
        assert!(!uploads.is_empty(), "首次应导出至少一张 atlas 上传");
        assert!(uploads.iter().any(|u| u.id == 1000), "应包含 mask atlas 上传");
        assert!(uploads.iter().all(|u| !u.premul), "atlas 必须直通 alpha");
        assert_eq!(atlas.take_uploads().len(), 0, "内容未变不应重复上传");
    }

    #[test]
    fn lru_evicts_stale_glyphs() {
        let mut fs = font_system();
        let mut swash = SwashCache::new();
        let mut atlas = GlyphAtlas::new(2000, 2001);
        let keys = shape_keys(&mut fs, "LRU", 28.0);
        assert!(!keys.is_empty());

        atlas.begin_frame();
        for &ck in &keys {
            let _ = atlas.get_or_insert(&mut fs, &mut swash, ck);
        }
        let (m0, _) = atlas.cache_len();
        assert!(m0 > 0);

        // 推进 8 帧但不引用 → trim(4) 应全部驱逐。
        for _ in 0..8 {
            atlas.begin_frame();
        }
        let (ev_m, _) = atlas.trim(4);
        assert_eq!(ev_m, m0, "过期字形应被全部驱逐");
        assert_eq!(atlas.cache_len().0, 0);
    }

    #[test]
    fn growth_reblits_and_preserves_glyphs() {
        let mut fs = font_system();
        let mut swash = SwashCache::new();
        let mut atlas = GlyphAtlas::new(3000, 3001);
        // 收集足量不同字形（多语言）触发布局与图集扩容。
        let text = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789文字渲染测试";
        let keys = shape_keys(&mut fs, text, 40.0);
        assert!(keys.len() > 60);

        atlas.begin_frame();
        // 扩容前记录每个 mask 字形的 coverage 校验和（逐字形，而非只取第一个）。
        let mut before: HashMap<CacheKey, u64> = HashMap::new();
        let mut placed = 0;
        for ck in &keys {
            if let Some(p) = atlas.get_or_insert(&mut fs, &mut swash, *ck) {
                placed += 1;
                if p.kind == GlyphKind::Mask {
                    let x = p.uv[0] as u32;
                    let y = p.uv[1] as u32;
                    let sum: u64 = (0..p.height as u32)
                        .flat_map(|dy| (0..p.width as u32).map(move |dx| (dx, dy)))
                        .map(|(dx, dy)| atlas.mask_pixel(x + dx, y + dy)[3] as u64)
                        .sum();
                    before.insert(*ck, sum);
                }
            }
        }
        let ((mw, _), _) = atlas.atlas_size();
        assert!(mw > ATLAS_INIT, "大量字形应触发 atlas 扩容");
        assert!(placed > 60);

        // 扩容后重新查同一批 key，全部命中且逐字形 coverage 校验和一致（re-blit 正确）。
        for (ck, expected_sum) in &before {
            let p = atlas.get_or_insert(&mut fs, &mut swash, *ck).expect("扩容后仍应命中");
            assert_eq!(p.kind, GlyphKind::Mask);
            let x = p.uv[0] as u32;
            let y = p.uv[1] as u32;
            let sum: u64 = (0..p.height as u32)
                .flat_map(|dy| (0..p.width as u32).map(move |dx| (dx, dy)))
                .map(|(dx, dy)| atlas.mask_pixel(x + dx, y + dy)[3] as u64)
                .sum();
            assert_eq!(sum, *expected_sum, "扩容后字形 {:?} 的 coverage 应一致", ck);
        }
    }

    #[test]
    fn adapter_emits_ordered_glyph_prims_into_frame() {
        let mut fs = font_system();
        let mut swash = SwashCache::new();
        let mut atlas = GlyphAtlas::new(4000, 4001);
        let mut cache = LayoutShapeCache::new();
        let draw = TextDraw {
            text: "Gox 文字".into(),
            origin: [10.0, 20.0],
            font_size: 32.0,
            weight: 400,
            color: [255.0, 0.0, 0.0, 255.0],
            max_width: None,
            clip: [0.0; 4],
            alpha: 1.0,
            rotate: 0.0,
            fontset_version: 1,
        };

        // 构造带一个前置 Quad 的帧，字形应 splice 到 Quad 之后（保持 Quad→Glyph 顺序）。
        let mut frame = GpuFrame::new(200, 60, [0.0, 0.0, 0.0, 255.0]);
        frame.prims.push(Prim::Quad(gx_gpu::Quad {
            rect: [0.0, 0.0, 200.0, 60.0], clip: [0.0; 4],
            color: [30.0, 30.0, 30.0, 255.0], radius: 0.0, border: 0.0,
            grad: None, rotate: 0.0, corner_pow: 2.0, arc: [0.0, 0.0],
        }));
        let quad_prims = frame.prims.len();

        let batch = shape_text_to_batch(&mut fs, &mut swash, &mut atlas, &mut cache, &draw);
        assert!(!batch.prims.is_empty(), "真实文本应产出字形图元");
        let glyph_count = batch.prims.len();
        for prim in &batch.prims {
            match prim {
                Prim::Glyph(g) => {
                    assert!(g.rect[2] > 0.0 && g.rect[3] > 0.0);
                    assert!(g.atlas_id == 4000 || g.atlas_id == 4001);
                    assert_eq!(g.color, [255.0, 0.0, 0.0, 255.0]);
                    assert_eq!(g.alpha, 1.0);
                }
                _ => panic!("shape_text_to_batch 只应产出 Prim::Glyph"),
            }
        }

        splice_batch_into_frame(&mut frame, batch, quad_prims);
        assert_eq!(frame.prims.len(), quad_prims + glyph_count);
        assert!(matches!(frame.prims[0], Prim::Quad(_)), "前置 Quad 应保持在字形之前");
        assert!(matches!(frame.prims[1], Prim::Glyph(_)), "字形应紧随 Quad 进入统一序列");
        assert!(!frame.uploads.is_empty(), "atlas 上传应合入 GpuFrame");

        // 二次 emit：文本内容未变 → layout cache 命中，跳过 shaping。
        let _batch2 = shape_text_to_batch(&mut fs, &mut swash, &mut atlas, &mut cache, &draw);
        assert_eq!(cache.stats().0, 1, "重复文本应命中 Text Layout Cache");
    }

    #[test]
    fn real_glyphs_render_through_unified_gpu_pipeline() {
        // 关键命题：glyph_atlas 产出的真实字形位图，经 Prim::Glyph 走 gx_gpu 的
        // tex 管线（真实 wgpu + llvmpipe）渲染，像素确实出现在画面上且与 Quad 交错。
        let mut fs = font_system();
        let mut swash = SwashCache::new();
        let mut atlas = GlyphAtlas::new(5000, 5001);
        let mut cache = LayoutShapeCache::new();

        let draw = TextDraw {
            text: "G".into(),
            origin: [4.0, 4.0],
            font_size: 48.0,
            weight: 400,
            color: [255.0, 0.0, 0.0, 255.0], // 红色文字
            max_width: None,
            clip: [0.0; 4],
            alpha: 1.0,
            rotate: 0.0,
            fontset_version: 1,
        };
        let batch = shape_text_to_batch(&mut fs, &mut swash, &mut atlas, &mut cache, &draw);
        assert!(!batch.prims.is_empty(), "真实字形应产出图元");

        // 组装帧：先铺一个深色全屏 Quad，再把字形 splice 到其后（Quad→Glyph 顺序）。
        let mut frame = gx_gpu::GpuFrame::new(80, 80, [0.0, 0.0, 0.0, 255.0]);
        frame.prims.push(Prim::Quad(gx_gpu::Quad {
            rect: [0.0, 0.0, 80.0, 80.0], clip: [0.0; 4],
            color: [20.0, 20.0, 20.0, 255.0], radius: 0.0, border: 0.0,
            grad: None, rotate: 0.0, corner_pow: 2.0, arc: [0.0, 0.0],
        }));
        splice_batch_into_frame(&mut frame, batch, 1);

        let Ok(mut offscreen) = gx_gpu::Offscreen::new(80, 80) else {
            eprintln!("[skip] 无 GPU adapter，跳过真实字形离屏像素测试");
            return;
        };
        assert_eq!(offscreen.render(&frame), 0);
        let rgba = offscreen.read_rgba().expect("readback").to_vec();

        // redPixels：字形笔画处 R 明显高于背景（20）且高于 G/B。
        let mut red_pixels = 0usize;
        let mut max_red = 0u8;
        for px in rgba.chunks_exact(4) {
            if px[0] > 60 && px[0] > px[1] + 30 && px[0] > px[2] + 30 {
                red_pixels += 1;
                max_red = max_red.max(px[0]);
            }
        }
        assert!(red_pixels > 20, "真实字形应渲染出可见红色像素，实际 {red_pixels}");
        assert!(max_red > 150, "字形笔画中心应接近红色 tint，实际 max_r={max_red}");
    }

    #[test]
    fn layout_cache_hits_on_repeat() {
        let mut cache = LayoutShapeCache::new();
        let key = LayoutKey {
            text: "cache me".into(),
            font_size_bits: 24.0f32.to_bits(),
            weight: 400,
            width_bits: None,
            fontset_version: 1,
        };
        let k = key.clone();
        let _ = cache.get_or_shape(key, || vec![]);
        let _ = cache.get_or_shape(k, || vec![]);
        assert_eq!(cache.stats(), (1, 1));
    }
}
