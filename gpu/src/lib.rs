//! GX 独立 GPU 渲染管线（quad 管线）。
//!
//! 架构（三条硬约束）：
//!
//! 1. **GPU 优先**：默认构建（feature `gpu`）走 wgpu（Vulkan/Metal/DX12/GL），
//!    同一份 WGSL shader 三端统一。
//! 2. **CPU 接管同一套 API（打包期选型，非运行时检测）**：绘制指令统一表达为
//!    [`GpuFrame`]（GPU 形状的纯数据模型）。feature `cpu` 构建 tiny-skia 软光栅
//!    实现，feature `gpu` 构建 wgpu 实现——两套实现**不同时编译**（包体积各自
//!    最小），由打包命令选定：
//!      - GPU 版：`cargo build`（默认）
//!      - CPU 版：`cargo build --no-default-features --features cpu`
//!    API（GpuFrame / C ABI）不随 feature 变化，调用方代码零改动。
//!    GPU 构建下适配器不可用直接报错，不静默回退。
//! 3. **独立抽离**：本 crate 不依赖 GX 场景/协议/布局，只消费 `GpuFrame`。
//!    产物 rlib（Rust 后端直用）+ staticlib（Go CGO / Android NDK 经 C ABI）。
//!
//! 绘制模型：
//!   - [`Prim::Quad`]：SDF 圆角矩形（纯色 / 线性渐变 / 描边环），抗锯齿由
//!     shader/SDF 软边给出，CPU 后端用 tiny-skia 路径等效实现；
//!   - [`Prim::Tex`]：纹理四边形（图片/视频/canvas 光栅），UV 窗口采样 +
//!     圆角遮罩，源数据按预乘 alpha 处理（tiny-skia Pixmap 口径）；
//!   - [`Prim::Glyph`]：字形四边形（语义独立的文字绘制指令）。语义层区分
//!     Mask（coverage 掩码 × tint 染色）/ Color（彩色 emoji 保留栅格色），
//!     执行层仍在 tex 管线下转成纹理实例，**不新增独立 GPU pipeline**。这样
//!     文字与 Quad/Tex 进入同一绘制序列、按 PaintCommand 顺序交错合批，消除
//!     独立 prepare/render/layer/clip/order 生命周期。上层尚未接 Swash 字形栅格化，
//!     当前用假 atlas 验证管线；本阶段文字主路径仍走 glyphon，像素零回归。
//!   - 裁剪：quad 几何已由上层与裁剪矩形求交（与旧 CPU 管线同口径），
//!     GPU 后端另设 scissor 硬裁软边溢出，CPU 后端直接按交集绘制；
//!   - 混合：全链路预乘 alpha、gamma 空间混合（对齐 tiny-skia/Skia raster）。
//!
//! 阴影不在后端实现：上层按 24 层近似算法分解成多条 Quad（与 Skia 端
//! paintShadow 同算法），两个后端自然一致。层数需足够多（≥~20）才不会出现
//! 同心台阶色带。

#[cfg(feature = "gpu")]
pub mod wgpu;
#[cfg(feature = "gpu")]
pub use wgpu::{QuadGpu, Offscreen};
#[cfg(feature = "cpu")]
pub mod cpu;
#[cfg(feature = "cpu")]
pub use cpu::CpuBackend;
pub mod capi;

/// 渐变色标最大数（uniform 表按 8 槽/渐变分配）。
pub const MAX_STOPS: usize = 8;
/// 渐变 uniform 表容量（每帧最多引用多少个不同渐变）。
pub const MAX_GRADIENTS: usize = 64;

/// 一帧的绘制指令集合（GPU 形状的纯数据模型）。
#[derive(Default, Debug, Clone)]
pub struct GpuFrame {
    pub w: u32,
    pub h: u32,
    /// 清屏色 RGBA（0..255）。
    pub clear: [f32; 4],
    /// 本帧纹理上传（按 id + key 去重，两个后端共用同一去重口径）。
    pub uploads: Vec<TexUpload>,
    /// 绘制图元，按文档序绘制（后画覆盖先画）。
    pub prims: Vec<Prim>,
    /// 待应用的 transform:rotate 角度（度，顺时针）。由调用方在追加某节点的
    /// 一组图元前设置，quad/tex/gradient 构造时读取并写入图元；默认 0。
    /// 这样无需改所有 quad/tex 调用点，也不影响 C ABI 消费者（始终 0）。
    pub pending_rotate: f32,
    /// 待应用的 transform 平移+缩放 [tx, ty, sx, sy]。由调用方在追加某节点
    /// 的一组图元前设置，quad/tex/gradient 构造时直接把几何变换烘焙进 rect
    /// （scale 绕盒中心、translate 平移），radius/border 按 sx/sy 均值缩放。
    /// sx/sy 已含等比 scale 与 RN scaleX/scaleY 非等比分量的乘积。默认
    /// [0,0,1,1]。这是仿射几何变换，无需改 WGSL/CPU 后端（它们只看到变换后的
    /// 矩形）；C ABI 消费者不设置，恒为单位变换。
    pub pending_transform: [f32; 4],
}

/// 纹理上传条目。`key` 由调用方给定（如源 Arc 指针 / 视频帧序号），
/// 后端据此跳过内容未变的重复上传。
#[derive(Debug, Clone)]
pub struct TexUpload {
    pub id: u32,
    pub key: u64,
    pub w: u32,
    pub h: u32,
    /// RGBA8，预乘与否由 `premul` 声明（tiny-skia Pixmap 数据为预乘）。
    pub data: std::sync::Arc<Vec<u8>>,
    pub premul: bool,
}

/// 单个图元。
#[derive(Debug, Clone)]
pub enum Prim {
    Quad(Quad),
    Tex(Tex),
    /// 字形四边形：语义独立于 [`Prim::Tex`]，但**执行时复用 tex 管线**。
    /// 上层 shaping/atlas 负责把每个字形填成一条 Glyph，进入统一绘制序列。
    Glyph(Glyph),
}

impl Prim {
    /// 裁剪矩形 [x, y, w, h]；w<=0 表示无裁剪。
    pub fn clip(&self) -> [f32; 4] {
        match self {
            Prim::Quad(q) => q.clip,
            Prim::Tex(t) => t.clip,
            Prim::Glyph(g) => g.clip,
        }
    }
}

/// SDF 圆角矩形：纯色填充 / 线性渐变 / 描边环三选一。
/// - `border > 0`：只画描边环（描边与填充由上层拆成两条 Quad，保证
///   「先填充后描边」与旧 tiny-skia 管线同序）；
/// - `grad`：线性渐变覆盖 `color`，方向 (dx, dy) 为单位向量（CSS 角度
///   语义：0°向上=（0,-1），90°向右=（1,0）），渐变线过盒子中心。
#[derive(Debug, Clone)]
pub struct Quad {
    /// 目标矩形 [x, y, w, h]（已与裁剪求交后的几何）。
    pub rect: [f32; 4],
    /// 裁剪矩形 [x, y, w, h]；w<=0 表示无裁剪。
    pub clip: [f32; 4],
    /// 颜色 RGBA（0..255）。
    pub color: [f32; 4],
    pub radius: f32,
    /// 描边宽度；>0 时本 Quad 表示描边环（带心路径径，与 tiny-skia
    /// stroke_path 同几何）。
    pub border: f32,
    pub grad: Option<Grad>,
    /// transform:rotate 角度（度）；shader 绕 rect 中心旋转。0=不旋转。
    pub rotate: f32,
    /// 圆角指数：2.0=quarter circle（默认，零回归）；≈1.38=Apple continuous corner
    /// （superellipse，经 grad.w spare 位传入 shader）。
    pub corner_pow: f32,
    /// 描边环的角度扇区 [start_deg, end_deg]（仅 border>0 时有效）。
    /// [0,0]（默认）= 整圈不裁剪，零回归。非整圈时 shader 只保留 local 坐标
    /// 落在该扇区内的描边像素，用于把 border-top-color 等单边边框画成圆弧
    /// （CSS border-top-color + border-radius 的标准 spinner 语义）。
    /// 角度口径：atan2(local.y, local.x)，屏幕 y 向下，范围 [-180,180]；
    /// end<start 表示跨越 ±180 的分界（如左边框 [135,-135]）。
    pub arc: [f32; 2],
}

/// 线性渐变。stops 的 pos 已归一化 0..1 且单调不减（上层归一化），
/// 每项 [pos, r, g, b, a]，0..255。上限 [`MAX_STOPS`]。
#[derive(Debug, Clone)]
pub struct Grad {
    pub dx: f32,
    pub dy: f32,
    pub stops: Vec<[f32; 5]>,
}

/// 纹理四边形。源数据经 [`TexUpload`] 按 `id` 注册；UV 窗口为源纹理
/// 像素坐标（支持 object-fit 的子矩形采样）；圆角遮罩按 `radius`。
#[derive(Debug, Clone)]
pub struct Tex {
    /// 目标矩形（已与裁剪求交）。
    pub rect: [f32; 4],
    pub clip: [f32; 4],
    pub id: u32,
    /// UV 窗口 [u0, v0, u1, v1]（源纹理像素坐标）。
    pub uv: [f32; 4],
    pub radius: f32,
    /// 整体透明度 0..1。
    pub alpha: f32,
    /// transform:rotate 角度（度）；shader 绕 rect 中心旋转。0=不旋转。
    pub rotate: f32,
    /// 圆角指数：2.0=quarter circle（默认）；≈1.38=Apple continuous corner。
    pub corner_pow: f32,
}

/// 字形采样模式。Mask/Color 共用同一纹理格式与同一 tex 管线，仅由实例属性
/// 区分采样语义——避免为 R8 mask / 彩色 emoji 各加一条绘制管线。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphKind {
    /// 普通字形：atlas 存 coverage（直通 alpha，premul=false），用 `color`
    /// 染色。输出 rgb=color.rgb×coverage，a=color.a×coverage×alpha（预乘域）。
    Mask,
    /// 彩色字形（如 emoji）：atlas 存栅格化后的颜色，保留采样 RGB，仅乘整体
    /// 透明度 `alpha`；`color` 仅其 alpha 通道作为可选调制（默认全 1）。
    Color,
}

/// 字形四边形。语义独立（Paint Scheduler 知道这是文字），字段全部复用 Gox
/// 现有类型口径（rect/clip/atlas_id/uv），不重复定义 Rect/Clip/Texture。
/// 执行时由 draw_range 转成 [`Tex`] 同款实例，共享 tex_pipeline 与合批逻辑。
#[derive(Debug, Clone)]
pub struct Glyph {
    /// 目标矩形 [x, y, w, h]（字形 advance/placement 后的屏幕位置，已求交）。
    pub rect: [f32; 4],
    /// 裁剪矩形 [x, y, w, h]；w<=0 表示无裁剪。
    pub clip: [f32; 4],
    /// 字形 atlas 纹理 id（经 [`TexUpload`] 注册，与图片共用上传通道）。
    pub atlas_id: u32,
    /// atlas 采样窗口 [u0, v0, u1, v1]（源纹理像素坐标）。
    pub uv: [f32; 4],
    /// Mask 染色色 / Color 调制色，RGBA 0..255。
    pub color: [f32; 4],
    /// 整体透明度 0..1。
    pub alpha: f32,
    /// transform:rotate 角度（度）；shader 绕 rect 中心旋转。0=不旋转。
    pub rotate: f32,
    /// 圆角指数：字形用默认 2.0（无圆角遮罩语义，cov_ss 走基础 SDF）。
    pub corner_pow: f32,
    /// 采样模式：Mask（coverage×tint）或 Color（保留栅格色）。
    pub kind: GlyphKind,
}

impl GpuFrame {
    pub fn new(w: u32, h: u32, clear: [f32; 4]) -> Self {
        GpuFrame { w, h, clear, uploads: Vec::new(), prims: Vec::new(), pending_rotate: 0.0, pending_transform: [0.0, 0.0, 1.0, 1.0] }
    }

    /// 把全部图元几何从逻辑像素等比放大到物理像素（hiDPI）。
    /// `s=1` 时为 no-op，保证 scale=1 平台行为不变。纹理 UV、颜色、渐变
    /// 色标不缩放（UV 是源纹理像素坐标，渐变 pos 已归一化）。
    pub fn scale(&mut self, s: f32) {
        if (s - 1.0).abs() < 1e-6 {
            return;
        }
        for prim in &mut self.prims {
            match prim {
                Prim::Quad(q) => {
                    for v in &mut q.rect { *v *= s; }
                    for v in &mut q.clip { *v *= s; }
                    q.radius *= s;
                    q.border *= s;
                }
                Prim::Tex(t) => {
                    for v in &mut t.rect { *v *= s; }
                    for v in &mut t.clip { *v *= s; }
                    t.radius *= s;
                }
                Prim::Glyph(g) => {
                    for v in &mut g.rect { *v *= s; }
                    for v in &mut g.clip { *v *= s; }
                    // uv 是 atlas 源纹理像素坐标、color/alpha 与缩放无关，不缩放。
                }
            }
        }
    }

    /// 把 transform 的平移+缩放烘焙进矩形几何（仿射变换）。
    /// sx/sy 绕矩形中心分别缩放宽高（CSS transform-origin 50% 50%），随后平移；
    /// sx/sy 已含等比 scale 与 RN scaleX/scaleY 非等比分量。
    /// 负 sx/sy（RN scaleX:-1 水平镜像 / scaleY:-1 垂直镜像）不改变矩形占据的
    /// 几何面积，故宽高取绝对值；内容镜像由 gradient()/tex() 翻转方向与 UV 处理。
    /// 与 rotate 组合时：rotate 由 shader 绕"变换后矩形"的中心处理，中心一致，
    /// 故整体等价于 CSS `translate(...) rotate(...) scale(...)` 语义。
    /// 圆角/边框在非等比缩放下无单一精确半径，取 min(|sx|,|sy|) 保守缩放（椭圆角
    /// 退化为等比圆角，不超过短边）。clip 是祖先 overflow 裁剪（父坐标系），
    /// 不随本节点 transform 改变。
    fn xform_rect(&self, rect: [f32; 4], radius: f32, border: f32) -> ([f32; 4], f32, f32) {
        let [tx, ty, sx, sy] = self.pending_transform;
        if sx == 1.0 && sy == 1.0 && tx == 0.0 && ty == 0.0 {
            return (rect, radius, border);
        }
        let [x, y, w, h] = rect;
        let (cx, cy) = (x + w * 0.5, y + h * 0.5);
        let (nw, nh) = (w * sx.abs(), h * sy.abs());
        let rs = sx.abs().min(sy.abs());
        ([cx + tx - nw * 0.5, cy + ty - nh * 0.5, nw, nh], radius * rs, border * rs)
    }

    /// 本节点是否含水平/垂直镜像（sx/sy 为负）。gradient/tex 据此翻转内容方向。
    fn mirror_flags(&self) -> (bool, bool) {
        let sx = self.pending_transform[2];
        let sy = self.pending_transform[3];
        (sx < 0.0, sy < 0.0)
    }

    /// 追加一条纯色圆角矩形。
    pub fn quad(&mut self, rect: [f32; 4], clip: [f32; 4], color: [f32; 4], radius: f32, border: f32) {
        self.quad_ex(rect, clip, color, radius, border, 2.0);
    }

    /// 同 quad，但可指定圆角指数（corner_pow）：1.38 时为 Apple continuous corner。
    pub fn quad_ex(&mut self, rect: [f32; 4], clip: [f32; 4], color: [f32; 4], radius: f32, border: f32, corner_pow: f32) {
        let (rect, radius, border) = self.xform_rect(rect, radius, border);
        self.prims.push(Prim::Quad(Quad { rect, clip, color, radius, border, grad: None, rotate: self.pending_rotate, corner_pow, arc: [0.0, 0.0] }));
    }

    /// 带角度扇区的描边环（CSS 单边边框圆角语义）。arc=[start,end] 度，
    /// local atan2 口径；[0,0]=整圈（退化为 quad_ex）。仅在 border>0 时生效。
    pub fn quad_arc(&mut self, rect: [f32; 4], clip: [f32; 4], color: [f32; 4], radius: f32, border: f32, arc: [f32; 2]) {
        let (rect, radius, border) = self.xform_rect(rect, radius, border);
        self.prims.push(Prim::Quad(Quad {
            rect, clip, color, radius, border, grad: None,
            rotate: self.pending_rotate, corner_pow: 2.0, arc,
        }));
    }

    /// 追加一条线性渐变圆角矩形。
    /// 镜像（scaleX/scaleY 为负）时翻转渐变方向分量，使渐变随内容一起镜像
    /// （与 CSS transform:scaleX(-1) 下子元素渐变方向翻转的语义一致）。
    pub fn gradient(&mut self, rect: [f32; 4], clip: [f32; 4], radius: f32, mut grad: Grad) {
        let (rect, radius, _) = self.xform_rect(rect, radius, 0.0);
        let (mx, my) = self.mirror_flags();
        if mx { grad.dx = -grad.dx; }
        if my { grad.dy = -grad.dy; }
        self.prims.push(Prim::Quad(Quad {
            rect, clip,
            color: [255.0, 255.0, 255.0, 255.0],
            radius, border: 0.0,
            grad: Some(grad),
            rotate: self.pending_rotate,
            corner_pow: 2.0,
            arc: [0.0, 0.0],
        }));
    }

    /// 追加一条纹理四边形。
    /// 镜像（scaleX/scaleY 为负）时按纹理尺寸翻转 UV 窗口，使图片随内容一起镜像。
    pub fn tex(&mut self, rect: [f32; 4], clip: [f32; 4], id: u32, mut uv: [f32; 4], radius: f32, alpha: f32) {
        let (rect, radius, _) = self.xform_rect(rect, radius, 0.0);
        let (mx, my) = self.mirror_flags();
        if mx || my {
            // UV 窗口在源纹理像素坐标系；翻转需纹理总宽高（按 id 查 uploads）。
            if let Some(up) = self.uploads.iter().find(|u| u.id == id) {
                if mx { uv = [up.w as f32 - uv[2], uv[1], up.w as f32 - uv[0], uv[3]]; }
                if my { uv = [uv[0], up.h as f32 - uv[3], uv[2], up.h as f32 - uv[1]]; }
            }
        }
        self.prims.push(Prim::Tex(Tex { rect, clip, id, uv, radius, alpha, rotate: self.pending_rotate, corner_pow: 2.0 }));
    }

    /// 追加一条字形四边形（语义独立、执行复用 tex 管线）。rotate 从 pending_rotate
    /// 读取，与其他图元构造保持一致；atlas 的几何缩放由上层 shaping 烘焙进 rect。
    pub fn glyph(
        &mut self,
        rect: [f32; 4],
        clip: [f32; 4],
        atlas_id: u32,
        uv: [f32; 4],
        color: [f32; 4],
        alpha: f32,
        kind: GlyphKind,
    ) {
        self.prims.push(Prim::Glyph(Glyph {
            rect, clip, atlas_id, uv, color, alpha,
            rotate: self.pending_rotate, corner_pow: 2.0, kind,
        }));
    }
}

/// CSS 角度（0°向上、顺时针）转方向向量（屏幕 y 向下）。
/// 与 Go 端 paintGradientBackgroundShader / 旧 tiny-skia gradient_shader 同口径。
pub fn css_angle_to_dir(angle_deg: f32) -> (f32, f32) {
    let rad = angle_deg.to_radians();
    (rad.sin(), -rad.cos())
}

/// 渐变线长度：盒子宽高在方向上的投影绝对值之和的一半。
/// 与 Go/Skia 端同算法——渐变线穿过中心，两端各延伸 len。
pub fn gradient_line_len(w: f32, h: f32, dx: f32, dy: f32) -> f32 {
    (w * dx.abs() + h * dy.abs()) * 0.5
}

/// 把上层 ClipRect（Option）转成 GpuFrame 裁剪矩形；None → w=0（无裁剪）。
pub fn clip_of(c: Option<(f32, f32, f32, f32)>) -> [f32; 4] {
    match c {
        None => [0.0, 0.0, 0.0, 0.0],
        Some((x, y, w, h)) => [x, y, w, h],
    }
}

// ---------- 测试：数据模型纯逻辑（两套后端共享语义的锚点） ----------

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> GpuFrame {
        let mut f = GpuFrame::new(100, 80, [10.0, 20.0, 30.0, 255.0]);
        f.quad([0.0, 0.0, 50.0, 40.0], [0.0, 0.0, 0.0, 0.0], [255.0, 0.0, 0.0, 255.0], 4.0, 0.0);
        f
    }

    #[test]
    fn quad_prim_carries_clip() {
        let f = frame();
        match &f.prims[0] {
            Prim::Quad(q) => {
                assert_eq!(q.rect, [0.0, 0.0, 50.0, 40.0]);
                assert_eq!(q.radius, 4.0);
                assert_eq!(q.color[0], 255.0);
            }
            _ => panic!("expect quad"),
        }
    }

    #[test]
    fn quad_arc_carries_sector_and_others_default_full() {
        // quad_arc 携带角度扇区；普通 quad/gradient 默认整圈 [0,0]（零回归）。
        let mut f = GpuFrame::new(100, 100, [0.0; 4]);
        f.quad_arc([10.0, 10.0, 40.0, 40.0], [0.0; 4], [10.0, 132.0, 255.0, 255.0], 20.0, 2.0, [-135.0, -45.0]);
        f.quad([0.0, 0.0, 5.0, 5.0], [0.0; 4], [255.0; 4], 0.0, 0.0);
        match &f.prims[0] {
            Prim::Quad(q) => {
                assert_eq!(q.arc, [-135.0, -45.0], "quad_arc 应携带扇区");
                assert_eq!(q.border, 2.0);
            }
            _ => panic!("expect quad"),
        }
        match &f.prims[1] {
            Prim::Quad(q) => assert_eq!(q.arc, [0.0, 0.0], "普通 quad 应默认整圈"),
            _ => panic!("expect quad"),
        }
    }

    #[test]
    fn tex_prim_carries_uv_and_alpha() {
        let mut f = GpuFrame::new(10, 10, [0.0; 4]);
        f.tex([0.0, 0.0, 8.0, 8.0], [0.0, 0.0, 0.0, 0.0], 7, [0.0, 0.0, 4.0, 4.0], 2.0, 0.5);
        match &f.prims[0] {
            Prim::Tex(t) => {
                assert_eq!(t.id, 7);
                assert_eq!(t.uv, [0.0, 0.0, 4.0, 4.0]);
                assert!((t.alpha - 0.5).abs() < 1e-6);
            }
            _ => panic!("expect tex"),
        }
    }

    #[test]
    fn clip_none_is_zero_width() {
        assert_eq!(clip_of(None), [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(clip_of(Some((1.0, 2.0, 3.0, 4.0))), [1.0, 2.0, 3.0, 4.0]);
        let f = frame();
        // 无裁剪的 quad：clip() 返回 w=0，后端按"无裁剪"处理。
        assert_eq!(f.prims[0].clip(), [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn css_angle_semantics_match_go_side() {
        // 0° 向上；90° 向右；180° 向下（与 Go paintGradientBackgroundShader 同口径）。
        let (dx, dy) = css_angle_to_dir(0.0);
        assert!(dx.abs() < 1e-6 && (dy + 1.0).abs() < 1e-6);
        let (dx, dy) = css_angle_to_dir(90.0);
        assert!((dx - 1.0).abs() < 1e-6 && dy.abs() < 1e-6);
        let (dx, dy) = css_angle_to_dir(180.0);
        assert!(dx.abs() < 1e-6 && (dy - 1.0).abs() < 1e-6);
    }

    #[test]
    fn gradient_line_matches_projection_formula() {
        // 竖直渐变在 100x50 盒上：len = (100*0 + 50*1)/2 = 25。
        let len = gradient_line_len(100.0, 50.0, 0.0, -1.0);
        assert!((len - 25.0).abs() < 1e-6);
    }

    /// transform:rotate 必须被写进图元，供 WGSL 绕盒中心旋转。
    #[test]
    fn pending_rotate_flows_into_prims() {
        let mut f = GpuFrame::new(64, 64, [0.0; 4]);
        f.pending_rotate = 180.0;
        f.quad([8.0, 8.0, 16.0, 16.0], [0.0; 4], [255.0, 0.0, 0.0, 255.0], 0.0, 0.0);
        f.tex([8.0, 8.0, 16.0, 16.0], [0.0; 4], 1, [0.0, 0.0, 4.0, 4.0], 0.0, 1.0);
        match &f.prims[0] {
            Prim::Quad(q) => assert_eq!(q.rotate, 180.0, "quad 未携带 rotate"),
            _ => panic!("expect quad"),
        }
        match &f.prims[1] {
            Prim::Tex(t) => assert_eq!(t.rotate, 180.0, "tex 未携带 rotate"),
            _ => panic!("expect tex"),
        }
        // 归零后新增图元不带旋转（避免泄漏到无 transform 的兄弟节点）。
        f.pending_rotate = 0.0;
        f.quad([0.0, 0.0, 1.0, 1.0], [0.0; 4], [0.0; 4], 0.0, 0.0);
        match &f.prims[2] {
            Prim::Quad(q) => assert_eq!(q.rotate, 0.0),
            _ => panic!("expect quad"),
        }
    }

    /// transform:translate/scale 是仿射几何变换，必须烘焙进图元 rect：
    /// sx=sy=2 绕中心把 [8,8,16,16] 变为 [0,0,32,32]（中心 16,16 不变，
    /// 左上角 16-16=0），再 translate(+10,-5) → [10,-5,32,32]；
    /// radius/border 按 min(sx,sy) 放大。
    #[test]
    fn pending_transform_baked_into_geom() {
        let mut f = GpuFrame::new(128, 128, [0.0; 4]);
        f.pending_transform = [10.0, -5.0, 2.0, 2.0];
        f.quad([8.0, 8.0, 16.0, 16.0], [0.0; 4], [255.0; 4], 3.0, 1.0);
        match &f.prims[0] {
            Prim::Quad(q) => {
                for (got, want) in q.rect.iter().zip([10.0, -5.0, 32.0, 32.0]) {
                    assert!((got - want).abs() < 1e-6, "rect got {:?} want [10,-5,32,32]", q.rect);
                }
                assert_eq!(q.radius, 6.0, "radius 未按 scale 缩放");
                assert_eq!(q.border, 2.0, "border 未按 scale 缩放");
                assert!((q.clip[2] <= 0.0), "clip 不应被 transform 改变");
            }
            _ => panic!("expect quad"),
        }
        // gradient/tex 同样应用变换。
        f.gradient([8.0, 8.0, 16.0, 16.0], [0.0; 4], 0.0, Grad { dx: 1.0, dy: 0.0, stops: vec![] });
        f.tex([8.0, 8.0, 16.0, 16.0], [0.0; 4], 1, [0.0; 4], 0.0, 1.0);
        match &f.prims[1] {
            Prim::Quad(q) => assert!((q.rect[0] - 10.0).abs() < 1e-6),
            _ => panic!("expect quad"),
        }
        match &f.prims[2] {
            Prim::Tex(t) => assert!((t.rect[0] - 10.0).abs() < 1e-6),
            _ => panic!("expect tex"),
        }
        // 复位后不再变换（避免泄漏到无 transform 兄弟节点）。
        f.pending_transform = [0.0, 0.0, 1.0, 1.0];
        f.quad([8.0, 8.0, 16.0, 16.0], [0.0; 4], [0.0; 4], 0.0, 0.0);
        match &f.prims[3] {
            Prim::Quad(q) => assert_eq!(q.rect, [8.0, 8.0, 16.0, 16.0]),
            _ => panic!("expect quad"),
        }
    }

    /// RN transform:[{scaleX:2},{scaleY:0.5}] 非等比缩放：
    /// sx=2 把宽 16→32，sy=0.5 把高 16→8，中心 (16,16) 不变，无平移时
    /// rect 为 [0,12,32,8]；radius/border 按 min(2,0.5)=0.5 缩放。
    #[test]
    fn pending_transform_nonuniform_scale_xy() {
        let mut f = GpuFrame::new(128, 128, [0.0; 4]);
        f.pending_transform = [0.0, 0.0, 2.0, 0.5];
        f.quad([8.0, 8.0, 16.0, 16.0], [0.0; 4], [255.0; 4], 4.0, 2.0);
        match &f.prims[0] {
            Prim::Quad(q) => {
                for (got, want) in q.rect.iter().zip([0.0, 12.0, 32.0, 8.0]) {
                    assert!((got - want).abs() < 1e-6, "rect got {:?} want [0,12,32,8]", q.rect);
                }
                assert_eq!(q.radius, 2.0, "radius 未按 min(sx,sy) 缩放");
                assert_eq!(q.border, 1.0, "border 未按 min(sx,sy) 缩放");
            }
            _ => panic!("expect quad"),
        }
    }

    /// RN transform:[{scaleX:-1}] 水平镜像：矩形占据面积不变（宽取绝对值），
    /// 中心 (16,16) 不变，rect 仍为 [8,8,16,16]；渐变方向 dx 翻转。
    #[test]
    fn pending_transform_mirror_flips_geometry_sign_and_grad() {
        let mut f = GpuFrame::new(128, 128, [0.0; 4]);
        f.pending_transform = [0.0, 0.0, -1.0, 1.0];
        f.quad([8.0, 8.0, 16.0, 16.0], [0.0; 4], [255.0; 4], 4.0, 2.0);
        match &f.prims[0] {
            Prim::Quad(q) => {
                assert_eq!(q.rect, [8.0, 8.0, 16.0, 16.0], "镜像不应产生负宽高");
                assert_eq!(q.radius, 4.0, "等比镜像 radius 不变");
            }
            _ => panic!("expect quad"),
        }
        // 渐变方向随镜像翻转：dx=1 → -1，dy 保持不变。
        f.gradient([8.0, 8.0, 16.0, 16.0], [0.0; 4], 0.0,
            Grad { dx: 1.0, dy: 0.0, stops: vec![] });
        match &f.prims[1] {
            Prim::Quad(q) => {
                let g = q.grad.as_ref().unwrap();
                assert_eq!(g.dx, -1.0, "scaleX:-1 应翻转渐变 dx");
                assert_eq!(g.dy, 0.0);
            }
            _ => panic!("expect quad"),
        }
        // 复位后不镜像（避免泄漏到兄弟节点）。
        f.pending_transform = [0.0, 0.0, 1.0, 1.0];
        f.gradient([8.0, 8.0, 16.0, 16.0], [0.0; 4], 0.0,
            Grad { dx: 1.0, dy: 0.0, stops: vec![] });
        match &f.prims[2] {
            Prim::Quad(q) => assert_eq!(q.grad.as_ref().unwrap().dx, 1.0),
            _ => panic!("expect quad"),
        }
    }

    /// Prim::Glyph 是语义独立的一等图元：glyph() 构造器保留 clip/uv/color/kind，
    /// 且与其他图元一样消费 pending_rotate；clip() 能取到字形裁剪框。
    #[test]
    fn glyph_prim_carries_semantic_fields() {
        let mut f = GpuFrame::new(64, 64, [0.0; 4]);
        f.pending_rotate = 90.0;
        f.glyph(
            [8.0, 8.0, 16.0, 16.0], [4.0, 4.0, 20.0, 20.0], 7,
            [0.0, 0.0, 8.0, 8.0], [255.0, 0.0, 0.0, 255.0], 0.5, GlyphKind::Mask,
        );
        match &f.prims[0] {
            Prim::Glyph(g) => {
                assert_eq!(g.rect, [8.0, 8.0, 16.0, 16.0]);
                assert_eq!(g.clip, [4.0, 4.0, 20.0, 20.0]);
                assert_eq!(g.atlas_id, 7);
                assert_eq!(g.uv, [0.0, 0.0, 8.0, 8.0]);
                assert_eq!(g.color, [255.0, 0.0, 0.0, 255.0]);
                assert_eq!(g.alpha, 0.5);
                assert_eq!(g.kind, GlyphKind::Mask);
                assert_eq!(g.rotate, 90.0, "glyph 未消费 pending_rotate");
            }
            _ => panic!("expect glyph"),
        }
        assert_eq!(f.prims[0].clip(), [4.0, 4.0, 20.0, 20.0]);
    }
}
