//! 渲染内核：消费二进制协议 FrameView（零拷贝视图），用 tiny-skia 图形 + glyphon 文本渲染。
//! 布局采用与 host flex 语义一致的主轴排布（fragment 透明透传）。

use crate::paint::*;
use crate::protocol::InputEvent;
use crate::util::*;
use glyphon::{
    Attrs, Buffer, Cache, Color, ColorMode, Family, FontSystem, Metrics, Resolution, Shaping,
    SwashCache, TextArea, TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
};
use glyphon::cosmic_text::Align;
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use wgpu::{
    Backends, CompositeAlphaMode, DeviceDescriptor, Instance, InstanceDescriptor, MemoryHints,
    MultisampleState, PresentMode, RequestAdapterOptions, SurfaceConfiguration, TextureFormat,
    TextureUsages,
};

/// 单行文字基线对齐 web/CSS 的上移校准（按字号的线性系数）。
///
/// 两端统一字体栈后（web golden 注入 -apple-system/system-ui/Noto Sans 栈，
/// Rust 默认族 Noto Sans），字形已同源；残余偏差仅来自行盒排布：Rust 默认
/// line-height=1.35×size，浏览器 normal≈1.2×size。golden 实测字号16px 时
/// Rust 字形比 web 偏高约 2px（质心 Δ=-2.0），故需上移约 0.05×size 抵消。
/// 该系数在字体栈统一前为 0.175（旧衬线基准），切换 Noto Sans 后重新标定。
/// 仅作用于单行文字的绘制 top，不改布局/测量口径；多行行距差异属布局语义
/// 不在此处理。
const WEB_SINGLE_LINE_BASELINE_CALIB: f32 = 0.05;

/// 单行文字基线上移校准量（物理像素）。多行文字返回 0（行距差异属布局语义）。
/// 抽为纯函数便于单测锁定契约。
fn web_baseline_calib(line_count: usize, size: f32, scale: f32) -> f32 {
    if line_count <= 1 {
        WEB_SINGLE_LINE_BASELINE_CALIB * size * scale
    } else {
        0.0
    }
}

/// 把逻辑坐标的裁剪矩形换算为物理像素 scissor `(x, y, w, h)`，供
/// `RenderPass::set_scissor_rect` 使用。与 `gx_gpu` 的 `set_scissor` 同口径：
/// 逻辑坐标 * scale → 向外取整 → 夹到 frame；完全在外返回宽或高为 0。
///
/// 这是文字 overflow 裁剪的核心：glyphon 0.12 的 `TextRenderer::render` 只
/// set_pipeline/draw，不设 scissor，因此完全沿用调用方在此设置的 scissor 状态，
/// 从而对字形做像素级硬裁剪（而非字形级 TextBounds 剔除留下的 "探出边界"）。
/// 抽为纯函数便于单测锁定坐标换算与边界语义。
fn text_clip_scissor(
    clip: ClipRect,
    scale: f32,
    frame_w: u32,
    frame_h: u32,
) -> (u32, u32, u32, u32) {
    let (x, y, w, h) = match clip {
        None => return (0, 0, frame_w.max(1), frame_h.max(1)),
        Some(v) => v,
    };
    if w <= 0.0 || h <= 0.0 {
        return (0, 0, 0, 0);
    }
    let fw = frame_w as f32;
    let fh = frame_h as f32;
    let x0 = (x * scale).max(0.0).floor();
    let y0 = (y * scale).max(0.0).floor();
    let x1 = ((x + w) * scale).min(fw).ceil();
    let y1 = ((y + h) * scale).min(fh).ceil();
    let ix0 = x0.min(fw) as u32;
    let iy0 = y0.min(fh) as u32;
    let ix1 = x1.max(ix0 as f32) as u32;
    let iy1 = y1.max(iy0 as f32) as u32;
    let rw = ix1.saturating_sub(ix0).min(frame_w.saturating_sub(ix0));
    let rh = iy1.saturating_sub(iy0).min(frame_h.saturating_sub(iy0));
    (ix0, iy0, rw, rh)
}

#[cfg(test)]
mod tests_scroll_geometry {
    use super::*;
    use crate::paint::{scroll_geometry_from_boxes, ScrollNodeMeta};
    use std::collections::HashMap;

    fn meta(overflow: &str, class: &str) -> ScrollNodeMeta {
        ScrollNodeMeta {
            overflow: overflow.into(),
            class: class.into(),
        }
    }

    /// 复现 vidpeek 剧集区：overflow:auto 容器是无事件的 div（无 hitbox），
    /// 内含 131 个 chip。光标落在 chip 上必须能找到容器并算出 max_scroll>0。
    /// 旧实现靠 hitbox 找容器 → 容器无 hitbox → 返回 false 滚不动。
    #[test]
    fn eventless_overflow_container_is_scrollable() {
        // node_boxes: (x,y,w,h,nid)，root=1；容器=2 (overflow:auto, 高 152)；chip=3..
        let mut boxes: Vec<(f32, f32, f32, f32, u64)> = vec![
            (0.0, 0.0, 800.0, 600.0, 1),
            (400.0, 100.0, 360.0, 152.0, 2), // 剧集网格容器，可视高 152
        ];
        // 30 行 chip，每行高 30 → 内容高 ~900，远超 152。
        for i in 0..30 {
            boxes.push((400.0, 100.0 + i as f32 * 30.0, 60.0, 30.0, 10 + i as u64));
        }
        let mut m = HashMap::new();
        m.insert(1u64, meta("visible", ""));
        m.insert(2u64, meta("auto", "")); // 无 class gx-editor，无 on* 事件
        for i in 0..30 {
            m.insert(10 + i as u64, meta("visible", ""));
        }
        let mut p = HashMap::new();
        p.insert(1u64, 0u64);
        p.insert(2u64, 1u64);
        for i in 0..30 {
            p.insert(10 + i as u64, 2u64);
        }
        // 光标落在容器内的一个 chip 上
        let got = scroll_geometry_from_boxes(&boxes, &m, &p, 430.0, 250.0);
        assert!(got.is_some(), "无事件 overflow 容器应能被识别为滚动目标");
        let (nid, _by, bh, max_scroll) = got.unwrap();
        assert_eq!(nid, 2, "应命中内层剧集容器");
        assert!((bh - 152.0).abs() < 0.01);
        assert!(max_scroll > 0.0, "内容 900 高应可滚动，max_scroll={max_scroll}");
    }

    /// 嵌套滚动容器取最内层（面积最小）：光标同时在右栏与剧集网格内。
    #[test]
    fn innermost_scroll_container_wins() {
        let boxes: Vec<(f32, f32, f32, f32, u64)> = vec![
            (0.0, 0.0, 800.0, 600.0, 1),
            (400.0, 0.0, 360.0, 600.0, 2),   // 右栏 overflow:auto
            (400.0, 100.0, 360.0, 152.0, 3), // 剧集网格 overflow:auto
            (400.0, 100.0, 60.0, 30.0, 10),  // chip
        ];
        let mut m = HashMap::new();
        m.insert(1u64, meta("visible", ""));
        m.insert(2u64, meta("auto", ""));
        m.insert(3u64, meta("auto", ""));
        m.insert(10u64, meta("visible", ""));
        let mut p = HashMap::new();
        p.insert(1u64, 0);
        p.insert(2u64, 1);
        p.insert(3u64, 2);
        p.insert(10u64, 3);
        let (nid, _, _, _) = scroll_geometry_from_boxes(&boxes, &m, &p, 430.0, 120.0).unwrap();
        assert_eq!(nid, 3, "应取最内层剧集网格容器");
    }

    /// 编辑器区（class gx-editor）不接管，交回 Go 翻译层。
    #[test]
    fn editor_container_is_skipped() {
        let boxes: Vec<(f32, f32, f32, f32, u64)> = vec![
            (0.0, 0.0, 800.0, 600.0, 1),
            (0.0, 0.0, 400.0, 600.0, 2),
        ];
        let mut m = HashMap::new();
        m.insert(1u64, meta("visible", ""));
        m.insert(2u64, meta("auto", "gx-editor"));
        let mut p = HashMap::new();
        p.insert(1u64, 0);
        p.insert(2u64, 1);
        assert!(scroll_geometry_from_boxes(&boxes, &m, &p, 100.0, 100.0).is_none());
    }

    /// 全量帧重建会丢失镜像树上「表现层状态」scroll-top。
    /// collect_scroll_top 必须递归收集所有非零 scroll-top（按 nid），
    /// 供 apply_frame 重建后按 nid 恢复。
    #[test]
    fn collect_scroll_top_recurses_and_skips_zero() {
        use crate::binprotocol::NodeType;
        use crate::scene::SceneNode;
        let mut scroll_box = HashMap::new();
        scroll_box.insert("scroll-top".into(), "394.4".into());
        let root = SceneNode {
            typ: NodeType::Div, kind: "div".into(), id: "r".into(), nid: 1,
            text: String::new(), props: HashMap::new(), events: vec![],
            children: vec![
                SceneNode {
                    typ: NodeType::Div, kind: "div".into(), id: "".into(), nid: 263,
                    text: String::new(), props: scroll_box, events: vec![], children: vec![],
                },
                SceneNode {
                    typ: NodeType::Div, kind: "div".into(), id: "".into(), nid: 300,
                    text: String::new(),
                    props: { let mut m = HashMap::new(); m.insert("scroll-top".into(), "0".into()); m },
                    events: vec![], children: vec![],
                },
                SceneNode {
                    typ: NodeType::Div, kind: "div".into(), id: "".into(), nid: 400,
                    text: String::new(), props: HashMap::new(), events: vec![],
                    children: vec![SceneNode {
                        typ: NodeType::Div, kind: "div".into(), id: "".into(), nid: 401,
                        text: String::new(),
                        props: { let mut m = HashMap::new(); m.insert("scroll-top".into(), "88.0".into()); m },
                        events: vec![], children: vec![],
                    }],
                },
            ],
        };
        let mut out = Vec::new();
        collect_scroll_top(&root, &mut out);
        assert_eq!(out.len(), 2, "只收集非零 scroll-top，且递归到深层: {:?}", out);
        assert!(out.contains(&(263, "394.4".into())));
        assert!(out.contains(&(401, "88.0".into())));
        assert!(!out.iter().any(|(n, _)| *n == 300), "scroll-top=0 不应收集");
    }
}

#[cfg(test)]
mod tests_text_clip_scissor {
    use super::text_clip_scissor;

    #[test]
    fn none_clips_to_full_frame() {
        assert_eq!(text_clip_scissor(None, 1.0, 800, 600), (0, 0, 800, 600));
        assert_eq!(text_clip_scissor(None, 2.0, 800, 600), (0, 0, 800, 600));
    }

    #[test]
    fn scales_logical_clip_to_physical_pixels() {
        // 逻辑 (10,20,100,50) @2x → 物理 (20,40,200,100)。
        assert_eq!(
            text_clip_scissor(Some((10.0, 20.0, 100.0, 50.0)), 2.0, 800, 600),
            (20, 40, 200, 100)
        );
    }

    #[test]
    fn clamps_to_frame_bounds() {
        // 右/下越界被夹到 frame 边缘；x0/y0 为负夹到 0。
        assert_eq!(
            text_clip_scissor(Some((-10.0, -5.0, 1000.0, 1000.0)), 1.0, 800, 600),
            (0, 0, 800, 600)
        );
    }

    #[test]
    fn fully_outside_yields_empty_scissor() {
        // 完全在 frame 右侧之外 → 宽 0（不绘制）。
        let (_, _, w, _) = text_clip_scissor(Some((900.0, 10.0, 50.0, 50.0)), 1.0, 800, 600);
        assert_eq!(w, 0);
        // 完全在 frame 下方之外 → 高 0。
        let (_, _, _, h) = text_clip_scissor(Some((10.0, 700.0, 50.0, 50.0)), 1.0, 800, 600);
        assert_eq!(h, 0);
    }

    #[test]
    fn zero_size_clip_is_empty() {
        assert_eq!(text_clip_scissor(Some((10.0, 10.0, 0.0, 10.0)), 1.0, 800, 600), (0, 0, 0, 0));
    }
}

/// 滚动条淡出目标 alpha（纯函数，便于单测覆盖淡出时序契约）。
/// 滚动后 ~1.2s 保持不透明，1.2~1.7s 线性淡出，之后归零（滚动条消失）。
/// 无滚动条时恒为 0。注意调用方需在 idle 推进时每帧重算并置 need_rebuild，
/// 否则 alpha 会卡在旧值——这是 P1-1「滚动条永不淡出」的根因。
pub(crate) fn scrollbar_target_alpha(idle_ms: u128, has_bar: bool) -> f32 {
    if !has_bar {
        0.0
    } else if idle_ms < 1200 {
        1.0
    } else if idle_ms < 1700 {
        1.0 - (idle_ms - 1200) as f32 / 500.0
    } else {
        0.0
    }
}

/// 平台无关 Surface 提供者（BACKEND_ARCHITECTURE_V2 §七）：
/// "Renderer 可以跨平台，Surface 必须平台原生化"。渲染内核不 import 任何
/// 窗口库——winit / Android NDK / iOS CAMetalLayer / 嵌入式宿主各自实现本
/// trait，把原始句柄与像素尺寸注入 Renderer。
///
/// 安全契约：返回的句柄在 Renderer 存活期间必须保持有效。Renderer 同时持有
/// provider 本体（Arc<dyn SurfaceProvider>），且 surface 字段先于 provider
/// 字段声明（Rust 按声明顺序 drop：surface 先销毁，句柄来源最后销毁）。
pub trait SurfaceProvider: Send + Sync {
    /// 当前像素尺寸（物理像素；0 会被渲染内核钳到 1）。
    fn pixel_size(&self) -> (u32, u32);
    /// 当前逻辑尺寸（点；E2E 调试导出/命中坐标与逻辑布局对齐）。
    /// 默认与物理尺寸一致（scale=1 的平台/无头提供者）。
    fn logical_size(&self) -> (f32, f32) {
        let (w, h) = self.pixel_size();
        (w as f32, h as f32)
    }
    /// 物理像素 / 逻辑点倍率（hiDPI）。布局在逻辑空间进行，渲染/字形栅格化
    /// 按该倍率放大到物理 surface。默认 1（scale=1 的平台/无头提供者）。
    /// Android 高分屏注入 dpr；保证 dpr=1 时整条链路是 no-op。
    fn scale(&self) -> f32 {
        1.0
    }
    /// 平台 display 原始句柄（wgpu SurfaceTargetUnsafe::RawHandle 用）。
    fn raw_display_handle(&self) -> RawDisplayHandle;
    /// 平台 window/surface 原始句柄。
    fn raw_window_handle(&self) -> RawWindowHandle;
    /// 请求一次重绘（winit request_redraw / Choreographer / CADisplayLink）。
    /// 渲染内核不关心具体机制，只负责"脏了就喊一声"。
    fn request_redraw(&self);
    /// 是否为无窗口离屏提供者。true 时 Renderer 跳过 surface 创建/配置
    /// （这些只能对真实窗口做），仅构建布局/文本/GpuFrame——GPU 离屏渲染
    /// 由调用方用 gx_gpu::Offscreen 走真实 wgpu 管线完成。
    fn offscreen(&self) -> bool { false }
}

/// 无窗口离屏提供者（GX Offscreen 用）：给定像素尺寸与 DPR，不提供任何真实
/// 窗口句柄。Renderer::new 在 surface 创建失败时降级为 None，而 prepare()
/// 不碰 surface——因此本提供者能让同一套布局/文本/GpuFrame 构建跑在无显示器
/// 环境，供 GPU 离屏渲染（gx_gpu::Offscreen）复用真实绘制链路。
pub struct OffscreenProvider {
    w: u32,
    h: u32,
    scale: f32,
}

impl OffscreenProvider {
    pub fn new(w: u32, h: u32, scale: f32) -> Self {
        OffscreenProvider { w: w.max(1), h: h.max(1), scale: scale.max(0.01) }
    }
}

impl SurfaceProvider for OffscreenProvider {
    fn pixel_size(&self) -> (u32, u32) {
        (self.w, self.h)
    }
    fn logical_size(&self) -> (f32, f32) {
        (self.w as f32 / self.scale, self.h as f32 / self.scale)
    }
    fn scale(&self) -> f32 {
        self.scale
    }
    fn raw_display_handle(&self) -> RawDisplayHandle {
        // dangling 句柄从不被真实 surface 消费（创建失败已降级为 None）。
        RawDisplayHandle::AppKit(raw_window_handle::AppKitDisplayHandle::new())
    }
    fn raw_window_handle(&self) -> RawWindowHandle {
        RawWindowHandle::AppKit(raw_window_handle::AppKitWindowHandle::new(
            std::ptr::NonNull::dangling(),
        ))
    }
    fn request_redraw(&self) {}
    fn offscreen(&self) -> bool { true }
}

/// GPU 纹理缓存条目（Renderer 侧一级缓存）：按内容 key 索引，data 持 Arc
/// 跨帧保活；GPU/CPU 后端还有 (id, key) 二级去重，内容未变零上传。
struct TexEntry {
    id: u32,
    w: u32,
    h: u32,
    premul: bool,
    data: std::sync::Arc<Vec<u8>>,
    /// true=图片（key=源 Pixmap 指针，跨帧常驻）；false=视频帧/canvas 光栅
    /// （key 含帧序/代数，本帧不再引用即淘汰）。
    persistent: bool,
}

/// TextArea 的所有权化规格：buffer 用 Arc 与 glyph_cache 共享同一份 shaped
/// Buffer。glyphon 的 TextArea 内含 `&Buffer` 借用，无法跨线程入队——present
/// 线程据此重建 TextArea（render_frame_text）。
pub(crate) struct TextAreaSpec {
    pub(crate) buffer: std::sync::Arc<Buffer>,
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) scale: f32,
    pub(crate) bounds: TextBounds,
    pub(crate) color: Color,
    /// 该文字的裁剪矩形（逻辑坐标 x,y,w,h）。draw_frame 画文字段前据此
    /// 设置 GPU scissor，做像素级裁剪——替代 glyphon 的字形级 TextBounds
    /// 剔除（后者带 padding、跨边界字会整字探出，无法实现 overflow 隐藏）。
    /// None 表示不裁剪（如 inspector 覆盖层文字）。
    pub(crate) clip: ClipRect,
}

/// 单帧文本载荷（P4.7 文本随帧走）：prepare 产出的 per-frame 文本元数据，
/// 与 GpuFrame 一起经 present 通道传递。
///
/// 为什么必须有它（回归背景）：旧实现 glyphon `prepare`（字形顶点构建 + atlas
/// 上传）在 pump 线程执行，`render` 在 present 线程执行，两者共享同一个
/// text_renderer 内部顶点缓冲。通道积压 ≥2 帧时（busy 在 present 线程 recv
/// 后才置位、RedrawRequested 绕过节流门、100ms 超时兜底），后一帧的 prepare
/// 会在前一帧 render 之前覆盖顶点缓冲 → 前一帧用后一帧的文字绘制；且 pump
/// 每帧执行的 atlas.trim() 可能把仍在排队的帧正在引用的字形驱逐 → 该帧文字
/// 整段消失。两者都表现为「文本时有时无、取决于时序」。文本数据随帧入队后，
/// present 线程在 renderer 锁内背靠背 prepare → render → trim，严格原子配对，
/// 与通道深度彻底无关。
/// 一条绘制执行段——Paint Order 的可执行表达。由 prepare 阶段从 DisplayList
/// 的统一命令流编译而来，随帧入队；present 线程只机械按序执行。
///
/// 每段持有独立实例槽位 `slot`：wgpu 的 QuadGpu 与 glyphon 的 TextRenderer 都
/// 只有一个顶点缓冲，同一 render pass 内多次 prepare/write 会互相覆盖，故
/// 每段必须配独立实例（旧实现按固定 3 层分配，阶段 1b 改为按实际段数）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExecSeg {
    /// 绘制 `frame.prims[start..end]`（用第 `slot` 个 QuadGpu 实例）。
    Prim { start: usize, end: usize, slot: usize },
    /// 用第 `slot` 个 TextRenderer 画 `specs[start..end]`。选区背景已由
    /// compile_exec 拆成紧邻其前的独立 Prim 段（保证「先背景后文字」归属正确）。
    Text { start: usize, end: usize, slot: usize },
}

/// `build_gpu_frame` 的产物：图元帧 + 每个 shape/text 对应的 prim 区间。
/// shape 区间与 dl.shapes 等长、selection 区间与 dl.texts 等长——供执行段
/// 编译器把 Quad(shape_i)/Text(text_i) 命令翻译成精确的 prim 切片。
struct GpuFrameBuild {
    frame: gx_gpu::GpuFrame,
    /// shape_i 展开的 prim 区间 [start,end)。空 shape（被裁剪/零尺寸）起止相等。
    shape_prim_ranges: Vec<(usize, usize)>,
    /// text_i 的选区背景 prim 区间 [start,end)；无选区为 None。
    sel_prim_ranges: Vec<Option<(usize, usize)>>,
    /// 滚动条 thumb prim 区间 [start,end)；无滚动条为 None。
    scrollbar_prim_range: Option<(usize, usize)>,
}

#[derive(Default)]
pub(crate) struct FrameText {
    /// 所有权化文本规格池（按 texts 顺序 + inspector 尾部追加）。供执行段切片、
    /// CPUI 桥接按类型检索。
    pub(crate) specs: Vec<TextAreaSpec>,
    /// 绘制执行段序列——Paint Order 的权威。present 端按此顺序、按 slot 分配
    /// 独立实例执行，取代旧的 prim_ends/spec_ends 固定 3 层交替。
    pub(crate) segs: Vec<ExecSeg>,
}

pub struct Renderer {
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    config: SurfaceConfiguration,
    /// 本 surface 支持的 present 模式集合（创建期查询缓存）。present 线程化后
    /// 由 take_surface_parts 随 surface 一并移交 PresentHub（VSyncControl 依据）。
    present_modes: Vec<PresentMode>,
    /// wgpu surface（P4.6 present 线程化：创建后由 take_surface_parts 移交
    /// 专用渲染线程，本端 prepare 不再触碰）。
    surface: Option<wgpu::Surface<'static>>,
    /// GPU quad 管线（gx_gpu crate：三端统一 WGSL，GPU 优先）。layer 0 用本实例，
    /// 上层（scrim/浮层）用 layer_gpus——各自独立顶点缓冲，避免同 pass 多次 draw
    /// 覆盖共享缓冲（wgpu write_buffer 在 submit 时按序执行，多次写同一 buffer
    /// 会让先编码的 draw 读到最后一版数据）。
    pub(crate) gpu: gx_gpu::QuadGpu,
    /// 上层 quad 管线（layer 1..），按需惰性创建，与 gpu 共享 device/queue/format。
    layer_gpus: Vec<gx_gpu::QuadGpu>,
    /// 纹理一级缓存：内容 key → 条目。
    tex_cache: std::collections::HashMap<u64, TexEntry>,
    /// 逻辑键（图片源指针 / 视频节点 id 哈希 / canvas 内容哈希）→ 纹理 id。
    tex_ids: std::collections::HashMap<u64, u32>,
    next_tex_id: u32,
    /// 重建代数（canvas 光栅缓存键成分）。
    rebuild_gen: u64,
    width: u32,
    height: u32,
    /// 逻辑尺寸（点，scale 折算后）；resize 时随物理尺寸同步更新（E2E 调试导出）。
    logical: (f32, f32),
    /// 物理像素 / 逻辑点倍率（hiDPI）。布局在逻辑空间进行；绘制几何与字形
    /// 栅格化按此倍率放大到物理 surface。scale=1 的平台整条链路是 no-op。
    scale: f32,

    font_system: FontSystem,
    swash_cache: SwashCache,
    pub(crate) viewport: Viewport,
    pub(crate) atlas: TextAtlas,
    pub(crate) text_renderer: TextRenderer,
    /// 上层文字管线（layer 1..）：与 text_renderer 共享 atlas/font_system，但各自
    /// 独立顶点缓冲。glyphon 0.9 单个 TextRenderer 只有一个顶点缓冲，同 pass 多次
    /// prepare 会互相覆盖——分层绘制必须为每层配独立实例（离屏验证已确认可行）。
    layer_text_renderers: Vec<TextRenderer>,

    /// 常驻镜像场景树（Zed 式）：首帧快照建立，后续增量动作打补丁
    scene: Option<crate::scene::SceneNode>,
    /// 跨帧布局缓存（layout.rs）：纯绘制属性变化只重跑 emit，不重建布局。
    layout_cache: crate::layout::LayoutCache,
    /// 窗口背景色
    bg: (u8, u8, u8),
    /// 最近一次 DisplayList（供命中测试）
    display: DisplayList,
    /// 最近一次布局导出的实测尺寸，待渲染后经 eventCb 回传 Host（回流）。
    pending_measured: Vec<(u64, f32, f32)>,
    /// 区域级穿透（MousePassthrough 区域模式）上一次应用的输入形状（物理像素）。
    /// None = 尚未应用（首次/模式切换后必发）；Some 相同 = 跳过 XShape 调用。
    last_region: Option<Vec<crate::passthrough::InputRect>>,
    /// transition 插值引擎（跨帧持有动画状态）
    animator: crate::style::Animator,
    /// 动画时钟原点
    anim_origin: std::time::Instant,
    /// 滚动惯性状态表：容器 nid → 物理滑行状态。滚轮 kick 注入速度，
    /// 每帧 tick 推进并写回 scroll-top（越界经橡皮筋压缩 + 回弹）。
    scroll_flings: std::collections::HashMap<u64, crate::scroll_physics::ScrollFling>,
    /// 苹果滚动条淡入淡出：当前 alpha、上一次观测到的首个滚动条 scrollTop、
    /// 最近一次滚动发生的时刻（用于滚停后延迟淡出）。
    scrollbar_alpha: f32,
    scrollbar_last_top: f32,
    scrollbar_last_activity: std::time::Instant,
    /// 自上次 render 以来是否收到新帧数据（无变化帧跳过昂贵的布局/光栅化/文本整形）
    frame_dirty: bool,
    /// 上次 render 观测到的视频帧序号；新帧到达时置 frame_dirty 驱动重绘。
    video_frame_seq: u64,
    /// 本 Renderer 的 canvas 位图缓存 store id（审查 P1：多窗口隔离）。
    /// 每个 Renderer 独立分配，canvas_bitmap 的 key 带此前缀，retain_active
    /// 只淘汰自己的条目，避免多窗口交替渲染互相淘汰位图。
    bitmap_store_id: u64,
    /// 按稳定 node_id 缓存的字形：只 shape 新增/内容变化的文本，其余跨帧复用。
    /// 虚拟列表滚动跨 item 边界时只有进出视口的 1 个 ID 变化，其余全部命中，
    /// 比"整段签名一致才全复用"更精确——任何内容变化帧都能复用未变的项。
    glyph_cache: std::collections::HashMap<u64, GlyphEntry>,
    /// 缓存的文本区域屏幕坐标（供命中/调试）
    cached_areas_dirty: bool,
    /// 最近光标位置（MouseInput 事件不带坐标）
    cursor: (f32, f32),
    /// 当前 hover/active/focused 命中的节点 ID（伪状态样式 &:hover/&:active/&:focus 用）。
    /// lib.rs 在 CursorMoved / MouseInput 事件里经 set_hover/set_active/set_focused 更新。
    hovered_id: Option<String>,
    active_id: Option<String>,
    focused_id: Option<String>,
    /// Inspector 蒙层状态（gxinspect 联动调试）。None=无蒙层；Some=目标节点 id。
    /// 只存 id，rect 在 prepare() 布局之后按 nid 实时解析——这样首帧/离屏路径
    /// （设置时 display.node_boxes 尚未填充）也能正确定位，且跟随布局变化。
    /// 由 FFI gx_window_inspector_set/clear 经 lib.rs 设置；inspector 连接断开
    /// 时 Go 侧调 clear，下一帧起不再产出蒙层图元——蒙层自动消失。
    inspector_node: Option<String>,
    /// Inspector 实时属性编辑覆盖表：nid → {属性名 → 值}。
    /// 场景树由 Go 每帧 apply_frame 注入，直接改节点 props 会被下一帧冲掉；
    /// 覆盖表独立持有，每次 prepare() 在动画之后打到临时树上，delta 帧也冲不掉。
    /// 仅 GX_INSPECT=1 时由 C ABI 写入，发布路径为空 HashMap（热路径一次 is_empty 判断）。
    prop_overrides: std::collections::HashMap<u64, std::collections::HashMap<String, String>>,
    /// 平台 Surface 提供者（见 SurfaceProvider）。必须声明在 surface 之后：
    /// drop 时 surface 先销毁，raw handle 来源最后销毁（安全契约）。
    provider: std::sync::Arc<dyn SurfaceProvider>,
    /// Inspector 性能采样器。仅 GX_INSPECT=1 时 Some；发布路径 None（热路径只
    /// 判一次 is_none，~1ns）。采样只读帧数据，不触碰场景树/不触发重绘。
    perf: Option<crate::perf::Recorder>,
    /// Inspector 内存采样器。仅 GX_INSPECT=1 时 Some；发布路径 None。
    /// 每 500ms 节流采样 RSS + 场景树节点数到环形缓冲，不进每帧热路径。
    mem: Option<crate::mem::Recorder>,
    /// Inspector 重绘闪烁追踪器。仅 GX_INSPECT=1 时 Some，且默认关闭；
    /// 前端打开开关后，重建帧里 diff 变化节点并闪烁淡出。发布路径 None。
    repaint: Option<crate::repaint::Tracker>,
}

/// 冷启动阶段计时：仅当 GX_BOOT_PROFILE 设置时打印到 stderr（默认零开销）。
#[inline]
fn boot_mark(label: &'static str, since: std::time::Instant) {
    if std::env::var_os("GX_BOOT_PROFILE").is_some() {
        eprintln!("[boot] {label}: {:.2}ms", since.elapsed().as_secs_f64() * 1000.0);
    }
}

/// 审查修复（位图 store 泄漏）：Renderer 销毁时回收本 store 的全部位图。
///
/// 位图缓存是进程级全局表（canvas_bitmap::BITMAPS），不随 Renderer drop 自动
/// 释放；store_id 单调递增永不复用，若不显式清理，旧窗口的 Pixmap 永久泄漏。
/// 用 Drop 覆盖所有销毁路径（gx_window_destroy 的 `*slot = None`、错误清理、
/// 测试），比在某处显式调用更稳妥。只用 store_id（Copy u64），不触碰正在析构
/// 的其它字段，与各字段的自动 drop 顺序无冲突。
impl Drop for Renderer {
    fn drop(&mut self) {
        crate::canvas_bitmap::release_store(self.bitmap_store_id);
    }
}

impl Renderer {
    /// 从平台注入的 SurfaceProvider 构建渲染器（不依赖任何窗口库）。
    pub async fn new(provider: std::sync::Arc<dyn SurfaceProvider>) -> Self {
        let boot_total = std::time::Instant::now();
        let (raw_w, raw_h) = provider.pixel_size();
        let w = raw_w.max(1);
        let h = raw_h.max(1);
        let scale = provider.scale().max(0.01);
        // 布局在逻辑空间进行（CSS px 保持逻辑语义）；surface/viewport 用物理尺寸。
        // provider.logical_size() 是权威逻辑尺寸；若 provider 未覆盖（默认=物理），
        // 用物理/scale 兜底，保证 hiDPI 端点始终一致。
        let logical = {
            let (lw, lh) = provider.logical_size();
            if (lw - w as f32).abs() < 0.01 && (lh - h as f32).abs() < 0.01 && scale != 1.0 {
                (w as f32 / scale, h as f32 / scale)
            } else {
                (lw, lh)
            }
        };
        let t = std::time::Instant::now();
        // Android 软件渲染环境（模拟器 SwiftShader）只有 GLES adapter，没有 Vulkan。
        // 若 instance 同时启用 Vulkan+GL，create_surface_unsafe 用 ANativeWindow
        // 建 surface 时可能绑定到不被 GLES device 接受的路径 → Surface::configure
        // 抛 "Invalid surface"。诊断确认只有 GL adapter 时，把 instance 限定到 GL，
        // 让 surface/device 走同一后端。真机 Vulkan 路径不受影响（那里枚举到的是
        // Vulkan adapter，条件不成立）。
        let instance_desc = InstanceDescriptor::new_without_display_handle();
        // 环境变量强制后端（诊断/兜底）：GX_GPU_BACKEND=vulkan|gl|dx12。
        // 默认不变（Windows 上仍优先 Dx12）。用于绕开特定显卡+驱动上的
        // naga HLSL 翻译 panic（wgpu 25 Dx12 绑定堆路径）或验证其他后端。
        let instance_desc = match std::env::var("GX_GPU_BACKEND").as_deref() {
            Ok("vulkan") => InstanceDescriptor { backends: Backends::VULKAN, ..instance_desc },
            Ok("gl") => InstanceDescriptor { backends: Backends::GL, ..instance_desc },
            Ok("dx12") => InstanceDescriptor { backends: Backends::DX12, ..instance_desc },
            _ => instance_desc,
        };
        #[cfg(target_os = "android")]
        let instance_desc = InstanceDescriptor {
            backends: Backends::GL,
            ..instance_desc
        };
        let instance = Instance::new(instance_desc);
        // GL 垫底：wgpu 默认 request_adapter 在混合后端环境可能选中 GL，
        // 而 GL 对 X11/Wayland surface 兼容面最差（llvmpipe GL 直接 panic
        // "Surface does not support the adapter's queue family"）。先在原生
        // 后端（Vulkan/Metal/DX12）里挑 adapter，一个都没有才退 GL。
        // GX_GPU_BACKEND=gl 强制 GL 时 instance 已限定 GL，此处自然退到 GL。
        // wgpu 30 已移除 Backends::NATIVE；这里显式取原生后端（不含 BROWSER_WEBGPU/GL）。
        let native_backends = Backends::VULKAN | Backends::METAL | Backends::DX12;
        let adapter = match pollster::block_on(instance.enumerate_adapters(native_backends))
            .into_iter()
            .next()
        {
            Some(a) => a,
            None => instance
                .request_adapter(&RequestAdapterOptions::default())
                .await
                .expect("request_adapter"),
        };
        boot_mark("adapter", t);
        eprintln!(
            "[rust-backend] adapter: {} ({:?})",
            adapter.get_info().name,
            adapter.get_info().backend
        );
        // request_device 降级：部分软件/兼容适配器（如 Android 模拟器 SwiftShader
        // GLES）报告的 limits 低于 wgpu 默认值（典型：max_compute_workgroups_per_dimension
        // =0，而默认要求 65535），用 DeviceDescriptor::default() 会直接失败。
        // 先用默认 limits（保真正常设备行为），失败则退到设备实际支持的 limits 重试。
        let t = std::time::Instant::now();
        let (device, queue) = match adapter.request_device(&DeviceDescriptor {
            memory_hints: MemoryHints::MemoryUsage,
            ..Default::default()
        }).await {
            Ok(pair) => pair,
            Err(default_err) => {
                eprintln!(
                    "[rust-backend] request_device(默认 limits) 失败: {} —— 降级到 adapter.limits() 重试",
                    default_err
                );
                adapter
                    .request_device(&DeviceDescriptor {
                        required_limits: adapter.limits(),
                        memory_hints: MemoryHints::MemoryUsage,
                        ..DeviceDescriptor::default()
                    })
                    .await
                    .expect("request_device(adapter.limits 降级)")
            }
        };
        boot_mark("device", t);
        // 平台原生化注入：raw handle 建 surface（§七）。句柄在 Renderer 存活期
        // 保持有效由 provider 的安全契约保证（Renderer 持有 provider 本体）。
        // 无窗口离屏提供者（offscreen=true）完全没有 surface——跳过创建与配置
        // （dangling handle 在 llvmpipe 上 configure 会 panic），本端 prepare
        // 不碰 surface，GpuFrame 由调用方经 gx_gpu::Offscreen 真实 GPU 渲染。
        let surface = if provider.offscreen() {
            None
        } else {
            Some(unsafe {
                instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(provider.raw_display_handle()),
                    raw_window_handle: provider.raw_window_handle(),
                })
            }
            .expect("create_surface"))
        };
        // surface 配置项（format / alpha_mode / present_mode）必须从设备实际支持
        // 集合中选，绝不硬编码。Android Vulkan（如 Adreno 650）的 surface 通常：
        // formats 只有 Rgba8Unorm 系（无 Bgra8Unorm）、alpha_modes 只有 [Inherit]
        // （无 Opaque）——任一硬编码都会让 Surface::configure 抛 Validation Error
        // → panic → gx_android_new 返回 NULL → V2 初始化失败黑屏。
        // 选择策略：优先与桌面旧口径一致的项，缺失则退到设备支持的任意项。
        // 离屏提供者（offscreen=true）无 surface，沿用桌面默认三件套。
        let (fmt, alpha_mode, present_mode, supported_modes) = surface
            .as_ref()
            .map(|s| {
                let caps = s.get_capabilities(&adapter);
                let preferred_fmt = [
                    TextureFormat::Bgra8Unorm,
                    TextureFormat::Rgba8Unorm,
                    TextureFormat::Bgra8UnormSrgb,
                    TextureFormat::Rgba8UnormSrgb,
                ];
                let fmt = preferred_fmt
                    .iter()
                    .copied()
                    .find(|f| caps.formats.contains(f))
                    .or_else(|| {
                        caps.formats.iter().copied().find(|f| {
                            matches!(
                                f,
                                TextureFormat::Rgba8Unorm
                                    | TextureFormat::Bgra8Unorm
                                    | TextureFormat::Rgba8UnormSrgb
                                    | TextureFormat::Bgra8UnormSrgb
                            )
                        })
                    })
                    // 软渲染环境（Xvfb/llvmpipe 等）caps.formats 可能为空——
                    // 盲目索引会 panic。回退到 wgpu 桌面最通用的 Rgba8Unorm，
                    // configure 失败时由后续 get_current_texture 报错而非越界崩溃。
                    .unwrap_or(TextureFormat::Rgba8Unorm);
                // alpha：优先支持逐像素 alpha 的模式（透明窗口——框选覆盖层、
                // 贴图、键鼠浮窗——依赖它；Windows DX12 surface 若选 Opaque，
                // 透明窗全部按不透明合成渲染成黑块，真机实测）。不透明场景
                // alpha 恒为 1，PostMultiplied 与 Opaque 视觉等价，无副作用。
                // Android Vulkan 常只有 Inherit，仍在候选中。
                let alpha_mode = [
                    CompositeAlphaMode::PostMultiplied,
                    CompositeAlphaMode::PreMultiplied,
                    CompositeAlphaMode::Inherit,
                    CompositeAlphaMode::Opaque,
                ]
                .iter()
                .copied()
                .find(|m| caps.alpha_modes.contains(m))
                .unwrap_or(CompositeAlphaMode::Auto);
                // present：优先 Fifo（通用、无撕裂），否则设备支持的第一个。
                let present_mode = [
                    PresentMode::Fifo,
                    PresentMode::AutoVsync,
                    PresentMode::AutoNoVsync,
                    PresentMode::Mailbox,
                    PresentMode::Immediate,
                ]
                .iter()
                .copied()
                .find(|m| caps.present_modes.contains(m))
                .unwrap_or(PresentMode::Fifo);
                (fmt, alpha_mode, present_mode, caps.present_modes.clone())
            })
            .unwrap_or((
                TextureFormat::Bgra8Unorm,
                CompositeAlphaMode::Opaque,
                PresentMode::Fifo,
                Vec::new(),
            ));
        eprintln!(
            "[rust-backend] surface cfg: format={fmt:?} alpha={alpha_mode:?} present={present_mode:?}"
        );
        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format: fmt,
            width: w,
            height: h,
            present_mode,
            alpha_mode,
            color_space: wgpu::SurfaceColorSpace::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        let present_modes = if let Some(s) = surface.as_ref() {
            s.configure(&device, &config);
            supported_modes
        } else {
            Vec::new()
        };

        // 字体库：与测量端、族名查询共用同一套加载逻辑（util::load_extra_fonts），
        // 保证绘制字体 == 测量字体 == 族名存在性查询所依据的字体集合。
        // Windows/macOS 由 fontdb 自动扫描系统字体（Consolas/Menlo/PingFang），
        // Linux 精简环境由 load_extra_fonts 补 CJK/等宽兜底路径。
        let t = std::time::Instant::now();
        let mut font_system = FontSystem::new();
        crate::util::load_extra_fonts(&mut font_system);
        boot_mark("font_load", t);
        let swash_cache = SwashCache::new();
        let cache = Cache::new(&device);
        let viewport = Viewport::new(&device, &cache);
        // 文字颜色的色彩空间口径必须与渲染目标格式一致：glyphon 的 ColorMode::Accurate
        // 会在 shader 里把文字色 sRGB→linear，仅当目标是 *Srgb 格式（硬件负责把输出
        // 编码回 sRGB）时才正确。我们的交换链/离屏目标优先选非 sRGB 的 Bgra8Unorm，
        // Accurate 会让所有文字变暗一档（实测 #2dd4bf → #07a885、#a78bfa → #6342f4）。
        // 非 sRGB 目标必须用 ColorMode::Web（颜色直通，不转换）。
        let atlas_color_mode = if fmt.is_srgb() {
            ColorMode::Accurate
        } else {
            ColorMode::Web
        };
        let t = std::time::Instant::now();
        let mut atlas = TextAtlas::with_color_mode(&device, &queue, &cache, fmt, atlas_color_mode);
        let text_renderer =
            TextRenderer::new(&mut atlas, &device, MultisampleState::default(), None);
        boot_mark("text_pipeline", t);

        let t = std::time::Instant::now();
        let gpu = gx_gpu::QuadGpu::new(device.clone(), queue.clone(), fmt);
        boot_mark("gpu_pipeline", t);
        boot_mark("TOTAL_renderer_new", boot_total);
        Renderer {
            logical,
            scale,
            device,
            queue,
            config,
            present_modes,
            surface,
            gpu,
            layer_gpus: Vec::new(),
            tex_cache: std::collections::HashMap::new(),
            tex_ids: std::collections::HashMap::new(),
            next_tex_id: 1,
            rebuild_gen: 0,
            width: w,
            height: h,
            font_system,
            swash_cache,
            viewport,
            atlas,
            text_renderer,
            layer_text_renderers: Vec::new(),
            scene: None,
            layout_cache: crate::layout::LayoutCache::new(),
            bg: (11, 16, 32),
            display: DisplayList::new(),
            pending_measured: vec![],
            last_region: None,
            animator: crate::style::Animator::new(),
            anim_origin: std::time::Instant::now(),
            scroll_flings: std::collections::HashMap::new(),
            scrollbar_alpha: 0.0,
            scrollbar_last_top: 0.0,
            scrollbar_last_activity: std::time::Instant::now(),
            frame_dirty: true,
            video_frame_seq: 0,
            bitmap_store_id: crate::canvas_bitmap::new_store_id(),
            glyph_cache: std::collections::HashMap::new(),
            cached_areas_dirty: true,
            cursor: (0.0, 0.0),
            hovered_id: None,
            active_id: None,
            focused_id: None,
            inspector_node: None,
            prop_overrides: std::collections::HashMap::new(),
            provider,
            perf: crate::perf::Recorder::from_env(),
            mem: crate::mem::Recorder::from_env(),
            repaint: crate::repaint::Tracker::from_env(),
        }
    }

    /// 注入一帧协议数据：GRX1 全量快照重建镜像树；GRX2 增量动作打补丁。
    /// 返回是否成功应用（供日志/观测）。
    pub fn apply_frame(&mut self, bytes: &[u8]) -> bool {
        use crate::binprotocol::FrameView;
        use crate::scene::{DeltaView, SceneNode};
        if let Some(view) = FrameView::parse(bytes) {
            // 全量快照：建镜像树
            if let Some(mut root) = SceneNode::from_frame(&view) {
                // scroll-top 是渲染端「表现层状态」：Go 树从不声明它，由滚物理逐帧
                // 打补丁写进镜像树。视频播放/进度更新会间歇触发全量帧（GRX1 快照），
                // from_frame 重建整棵树会丢掉这个补丁 → 滚动位置瞬间归 0 → 用户看到
                // 「滚一下就被弹回、再滚像滚不动，滚动条也跟着消失」。
                // 修复：重建前从旧树按 nid 收集所有非零 scroll-top，重建后按 nid 恢复。
                // nid 跨帧稳定（GRX3 u64 直传）；换片源导致容器重建时 nid 变了，自然不恢复。
                let mut saved_scroll: Vec<(u64, String)> = Vec::new();
                if let Some(old) = self.scene.as_ref() {
                    collect_scroll_top(old, &mut saved_scroll);
                }
                if !saved_scroll.is_empty() {
                    for (nid, top) in &saved_scroll {
                        find_by_nid_mut(&mut root, *nid, &mut |n: &mut SceneNode| {
                            n.props.insert("scroll-top".into(), top.clone());
                        });
                    }
                }
                self.bg = root
                    .props
                    .get("bg")
                    .map(|s| parse_color(s))
                    .unwrap_or((11, 16, 32));
                self.scene = Some(root);
                self.frame_dirty = true;
                self.cached_areas_dirty = true;
                return true;
            }
        } else if let Some(delta) = DeltaView::parse(bytes) {
            // 增量动作：按 nodeID 打补丁
            if let Some(root) = self.scene.as_mut() {
                delta.apply(root);
                // 字形复用按 node_id + 内容签名逐项判定，无需区分是否纯滚动帧。
                self.frame_dirty = true;
                self.cached_areas_dirty = true;
                return true;
            }
        }
        false
    }

    pub fn set_cursor(&mut self, x: f32, y: f32) {
        self.cursor = (x, y);
    }

    pub fn cursor(&self) -> (f32, f32) {
        self.cursor
    }

    /// 当前 DPI 倍率（逻辑点 → 物理像素）。绘制端 `f.scale(self.scale)` 用它把
    /// 逻辑布局放大到物理 surface；输入命中必须用同一倍率做逆变换（物理→逻辑），
    /// 两者共用本字段保证口径严格一致（见 lib.rs 的 CursorMoved 处理）。
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// 取走本帧布局导出的实测尺寸（回流到 Host）。取后清空，避免重复回传。
    pub fn take_measured(&mut self) -> Vec<(u64, f32, f32)> {
        std::mem::take(&mut self.pending_measured)
    }

    /// 取走动画引擎累积的 transition*/animation* 合成事件（回流到 Host 派发）。
    /// 取后清空，避免重复回投。
    pub fn take_anim_events(&mut self) -> Vec<crate::style::AnimEvent> {
        self.animator.take_events()
    }

    /// 命中测试：返回坐标处的 node_id（供 hover/active 伪状态使用）。
    /// 与 hit_click 共用同一命中规则（浮层优先、最小面积、裁剪检查）。
    pub fn hit_node_id(&self, x: f32, y: f32) -> Option<String> {
        self.display.hit(x, y).map(|h| h.4.to_string())
    }

    /// 设置 hover 节点；返回 true 表示发生了变化（调用方据此决定 request_redraw）。
    /// 当前 hover 节点 ID。lib.rs 在 CursorMoved 里据此回投 mouse_leave/mouse_enter
    /// （Tooltip 的 onMouseEnter/onMouseLeave 依赖它，伪状态 hover 只重绘不派发事件）。
    pub fn hovered_id(&self) -> Option<String> {
        self.hovered_id.clone()
    }

    pub fn set_hover(&mut self, id: Option<String>) -> bool {
        if self.hovered_id == id {
            false
        } else {
            self.hovered_id = id;
            self.frame_dirty = true; // 状态变了必须重算样式覆盖
            true
        }
    }

    /// 设置 active 节点（鼠标按下/抬起）；返回是否变化。
    pub fn set_active(&mut self, id: Option<String>) -> bool {
        if self.active_id == id {
            false
        } else {
            self.active_id = id;
            self.frame_dirty = true;
            true
        }
    }

    /// 设置 focused 节点（点击输入框 / 失焦）；返回是否变化。
    /// 变化置 frame_dirty，下一帧重算 &:focus 覆盖。
    pub fn set_focused(&mut self, id: Option<String>) -> bool {
        if self.focused_id == id {
            false
        } else {
            self.focused_id = id;
            self.frame_dirty = true;
            true
        }
    }

    // ---------- Inspector 蒙层（gxinspect 联动调试） ----------

    /// 设置要高亮的节点（node_id 可为十进制 nid 字符串或旧字符串 id）。
    /// 只校验节点存在并记住 id；rect 在 prepare() 布局后按 nid 实时解析
    /// （延迟解析：首帧/离屏路径设置时 display 尚未布局，也能正确定位）。
    /// 找不到节点返回 false（不改变现有状态）。
    pub fn set_inspector(&mut self, node_id: &str) -> bool {
        let exists = self.scene.as_ref()
            .map(|root| Self::find_node(root, node_id).is_some())
            .unwrap_or(false);
        if !exists {
            return false;
        }
        self.inspector_node = Some(node_id.to_string());
        self.frame_dirty = true; // 静止帧也需重绘一次以显示蒙层
        true
    }

    /// 实时属性编辑：给节点设置属性覆盖（对接 Inspector 属性面板）。
    /// 覆盖值在每帧 prepare 的动画之后打到临时树，不受 Go 侧 apply_frame 影响。
    /// node_id 为十进制 nid 或旧字符串 id；返回是否找到该节点。
    pub fn set_node_prop(&mut self, node_id: &str, key: &str, value: &str) -> bool {
        let Some(nid) = self.scene.as_ref().and_then(|root| Self::find_nid(root, node_id)) else {
            return false;
        };
        self.prop_overrides
            .entry(nid)
            .or_default()
            .insert(key.to_string(), value.to_string());
        self.frame_dirty = true; // 属性变化必须重算布局/帧
        true
    }

    /// 清除某节点的一个属性覆盖（恢复为 Go 侧下发的原值）。
    pub fn clear_node_prop(&mut self, node_id: &str, key: &str) -> bool {
        let Some(nid) = self.scene.as_ref().and_then(|root| Self::find_nid(root, node_id)) else {
            return false;
        };
        let mut changed = false;
        if let Some(ov) = self.prop_overrides.get_mut(&nid) {
            changed = ov.remove(key).is_some();
            if ov.is_empty() {
                self.prop_overrides.remove(&nid);
            }
        }
        if changed {
            self.frame_dirty = true;
        }
        changed
    }

    /// 清空全部属性覆盖（Inspector 断连时恢复所有编辑）。
    pub fn clear_all_prop_overrides(&mut self) {
        if !self.prop_overrides.is_empty() {
            self.prop_overrides.clear();
            self.frame_dirty = true;
        }
    }

    /// 导出某节点的生效属性（原始 props 合并覆盖表），JSON 对象字符串。
    pub fn node_props_json(&self, node_id: &str) -> String {
        let Some(nid) = self.scene.as_ref().and_then(|root| Self::find_nid(root, node_id)) else {
            return "{}".into();
        };
        let Some(node) = self.scene.as_ref().and_then(|root| Self::find_node(root, node_id)) else {
            return "{}".into();
        };
        let mut props: std::collections::BTreeMap<String, String> =
            node.props.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        if let Some(ov) = self.prop_overrides.get(&nid) {
            props.extend(ov.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        serde_json::to_string(&props).unwrap_or_else(|_| "{}".into())
    }

    /// 设置重绘闪烁开关（Inspector 联动调试）。仅 GX_INSPECT=1 时有 tracker；
    /// 未启用时为空操作始终返回 true，发布路径零开销。
    pub fn set_repaint_flash(&mut self, on: bool) -> bool {
        if let Some(repaint) = self.repaint.as_mut() {
            repaint.set_enabled(on);
        }
        self.frame_dirty = true; // 重画一次以立即应用（关闭时清掉残留闪烁）
        true
    }

    /// 清除蒙层。返回是否确有变化。
    pub fn clear_inspector(&mut self) -> bool {
        if self.inspector_node.is_none() {
            false
        } else {
            self.inspector_node = None;
            self.frame_dirty = true;
            true
        }
    }

    /// 递归按字符串 id（十进制 nid 或旧 id）查节点，返回 nid。
    fn find_nid(root: &crate::scene::SceneNode, target: &str) -> Option<u64> {
        Self::find_node(root, target).map(|n| n.nid).filter(|&n| n != 0)
    }

    /// 递归按字符串 id 查节点引用。
    fn find_node<'a>(root: &'a crate::scene::SceneNode, target: &str) -> Option<&'a crate::scene::SceneNode> {
        if root.matches(target) {
            return Some(root);
        }
        for c in &root.children {
            if let Some(hit) = Self::find_node(c, target) {
                return Some(hit);
            }
        }
        None
    }

    /// 把 inspector 蒙层图元追加到已构建的帧（在场景图元之后，保证盖在最上层），
    /// 并把标签文本追加到 FrameText.specs。hiDPI 缩放在这里统一处理。
    fn apply_inspector_overlay(&mut self, frame: &mut gx_gpu::GpuFrame, text: &mut FrameText) {
        // 延迟解析：此时 display.node_boxes 已由 build_gpu_frame 布局填好。
        // 先把解析所需数据全部 borrow 出来算成 target（拥有值），再进入需要
        // &mut self.font_system 的循环，避免借用冲突。
        let target = {
            let Some(node_id) = self.inspector_node.clone() else { return; };
            let nid = self.scene.as_ref().and_then(|root| Self::find_nid(root, &node_id));
            if let Some(nid) = nid {
                if let Some(&(x, y, w, h, _)) = self.display.node_boxes.iter().find(|&&(_, _, _, _, n)| n == nid) {
                    let kind = self.scene.as_ref()
                        .and_then(|root| Self::find_node(root, &node_id))
                        .map(|n| n.kind.clone()).unwrap_or_default();
                    let label = format!("{}#{} {:.0}×{:.0}",
                        if kind.is_empty() { "node" } else { &kind }, node_id, w, h);
                    let box_model = self.display.node_box_models.iter()
                        .find(|(n, _)| *n == nid).map(|(_, bm)| bm.clone());
                    Some(crate::inspector_overlay::InspectorTarget {
                        node_id,
                        rect: [x, y, w, h],
                        label,
                        show_clip: false,
                        box_model,
                    })
                } else { None }
            } else { None }
        };
        let Some(target) = target else { return; };
        let scale = self.scale;
        let view_w = frame.w as f32 / scale.max(0.001);
        let view_h = frame.h as f32 / scale.max(0.001);
        let prims = crate::inspector_overlay::build_overlay(&target, view_w, view_h);
        for p in prims {
            match p {
                crate::inspector_overlay::OverlayPrim::Quad { rect, color, radius, border } => {
                    // quad 接受逻辑坐标 + pending_transform 单位矩阵；frame.scale() 在
                    // 返回前统一放大到物理像素。清掉 transform 避免继承上一节点的仿射。
                    frame.pending_rotate = 0.0;
                    frame.pending_transform = [0.0, 0.0, 1.0, 1.0];
                    frame.quad(
                        [rect[0], rect[1], rect[2], rect[3]],
                        [-1.0, -1.0, -1.0, -1.0], // clip<=0 表示无裁剪
                        color, radius, border,
                    );
                }
                crate::inspector_overlay::OverlayPrim::Text { x, y, text: s, size, color } => {
                    // 用 glyphon 直接 shape 一条 buffer（与 apply_frame 内同源），
                    // 坐标乘 scale 映射物理像素；字号保持逻辑值，scale 让栅格化清晰。
                    let mut buf = Buffer::new(&mut self.font_system, Metrics::new(size, size * 1.2));
                    let attrs = Attrs::new().family(Family::Monospace)
                        .weight(Weight::BOLD)
                        .color(Color::rgba(color[0] as u8, color[1] as u8, color[2] as u8, color[3] as u8));
                    buf.set_text(&s, &attrs, Shaping::Advanced, None);
                    // cosmic-text 0.19 的 set_text 只写入文本不再即时 shape
                    // （0.12 带 font_system 参数会立即 shape），而 glyphon 0.12
                    // 直接对 &Buffer 调 layout_runs()（不自动 shape）——
                    // layout_opt 全为 None 时读到零字形，文字整体不可见。
                    buf.shape_until_scroll(&mut self.font_system, false);
                    let left = x * scale;
                    let top = y * scale;
                    let w_px = (size * s.chars().count() as f32 * 0.72 + 8.0) * scale;
                    let h_px = (size * 1.5) * scale;
                    text.specs.push(TextAreaSpec {
                        buffer: std::sync::Arc::new(buf),
                        left, top, scale,
                        bounds: TextBounds {
                            left: left as i32, top: top as i32,
                            right: (left + w_px) as i32, bottom: (top + h_px) as i32,
                        },
                        color: Color::rgba(color[0] as u8, color[1] as u8, color[2] as u8, color[3] as u8),
                        clip: None, // inspector 覆盖层文字不裁剪
                    });
                }
            }
        }
    }

    /// 把重绘闪烁块画到帧上（绿色半透明填充 + 描边，按 age 淡出）。
    /// 仅开关打开且有活跃块时有图元输出；发布路径 repaint=None 直接返回。
    fn apply_repaint_overlay(&self, frame: &mut gx_gpu::GpuFrame) {
        let Some(repaint) = self.repaint.as_ref() else { return; };
        if !repaint.enabled() {
            return;
        }
        let visuals = repaint.visuals(std::time::Instant::now());
        if visuals.is_empty() {
            return;
        }
        let scale = self.scale;
        let view_w = frame.w as f32 / scale.max(0.001);
        let view_h = frame.h as f32 / scale.max(0.001);
        // 绿系重绘闪烁：填充 emerald，描边更亮的绿，透明度随 alpha 淡出。
        let fill: [f32; 4] = [16.0, 185.0, 129.0, 0.0];
        let stroke: [f32; 4] = [52.0, 211.0, 153.0, 0.0];
        for v in visuals {
            let [x, y, w, h] = v.rect;
            if w <= 0.0 || h <= 0.0 {
                continue;
            }
            // 裁到视口。
            let lx = x.max(0.0);
            let ly = y.max(0.0);
            let rx = (x + w).min(view_w);
            let ry = (y + h).min(view_h);
            if rx <= lx || ry <= ly {
                continue;
            }
            frame.pending_rotate = 0.0;
            frame.pending_transform = [0.0, 0.0, 1.0, 1.0];
            // 填充（半透明，随 age 衰减）。
            let mut f = fill;
            f[3] = v.alpha;
            frame.quad([lx, ly, rx - lx, ry - ly], [-1.0, -1.0, -1.0, -1.0], f, 2.0, 0.0);
            // 描边（略不透明，边界更清晰）。
            let mut s = stroke;
            s[3] = (v.alpha * 1.8).min(255.0);
            frame.quad([lx, ly, rx - lx, ry - ly], [-1.0, -1.0, -1.0, -1.0], s, 2.0, 1.5);
        }
    }

    // ---------- GPU 帧构建（GpuFrame：GPU/CPU 后端共用的纯数据） ----------

    /// 注册/获取纹理：logical 键 → 稳定 id；content key 变化 → 新上传条目
    /// （GPU/CPU 后端按 (id, key) 二级去重，内容未变零拷贝）。
    #[allow(clippy::too_many_arguments)]
    fn ensure_tex(
        &mut self,
        frame: &mut gx_gpu::GpuFrame,
        logical: u64,
        content: u64,
        w: u32,
        h: u32,
        premul: bool,
        data: std::sync::Arc<Vec<u8>>,
        persistent: bool,
    ) -> u32 {
        let id = match self.tex_ids.get(&logical) {
            Some(v) => *v,
            None => {
                let id = self.next_tex_id;
                self.next_tex_id += 1;
                self.tex_ids.insert(logical, id);
                id
            }
        };
        let cached = self
            .tex_cache
            .get(&content)
            .map(|e| e.id == id)
            .unwrap_or(false);
        if !cached {
            self.tex_cache.insert(
                content,
                TexEntry {
                    id,
                    w,
                    h,
                    premul,
                    data: data.clone(),
                    persistent,
                },
            );
        }
        frame.uploads.push(gx_gpu::TexUpload {
            id,
            key: content,
            w,
            h,
            data,
            premul,
        });
        id
    }

    /// 单边边框四扇区（屏幕 y 向下，atan2(local.y,local.x) ∈ [-180,180]）：
    /// index 0..3 = top/right/bottom/left，按对角线切分、严格 tile 全圆。
    /// [135,-135] 表示 left 跨越 ±180 分界。
    pub(crate) const EDGE_ARC_SECTORS: [[f32; 2]; 4] = [
        [-135.0, -45.0],
        [-45.0, 45.0],
        [45.0, 135.0],
        [135.0, -135.0],
    ];

    /// 单边边框的绘制策略：有圆角（draw_radius>1）时返回 arc 扇区（走描边环圆弧），
    /// 否则返回 None（走矩形细条，RN 分隔线零回归）。抽成纯函数便于单测。
    pub(crate) fn edge_arc_sectors(draw_radius: f32) -> Option<[[f32; 2]; 4]> {
        if draw_radius > 1.0 { Some(Self::EDGE_ARC_SECTORS) } else { None }
    }

    /// 描边最终 alpha：border 颜色 alpha（如 #ffffff14 = 20/255 发丝高光）
    /// 乘节点整体 opacity。旧实现硬编码 255，把半透明高光画成纯白实线。
    /// 抽成纯函数以便单测覆盖「alpha 保留」这一契约。
    pub(crate) fn border_draw_alpha(rgba_alpha: u8, node_alpha: f32) -> f32 {
        rgba_alpha as f32 * node_alpha.clamp(0.0, 1.0)
    }

    /// 把 DisplayList 编译成 GpuFrame。绘制序与旧 tiny-skia 管线逐 shape 一致：
    /// shadow → bg → gradient → img/video → canvas → border；随后 selection
    /// 背景、滚动条 thumb（overlay）；glyphon 文本由 render 在同一 pass 最后叠加。
    fn build_gpu_frame(&mut self, dl: &DisplayList) -> GpuFrameBuild {
        let mut f = gx_gpu::GpuFrame::new(
            self.width,
            self.height,
            [self.bg.0 as f32, self.bg.1 as f32, self.bg.2 as f32, 255.0],
        );
        let mut used_keys: Vec<u64> = Vec::new();
        // P2-6：本帧活跃 canvas 节点集合，末尾据此淘汰已销毁节点的持久位图。
        let mut active_canvases: std::collections::HashSet<String> = std::collections::HashSet::new();
        // per-shape prim 区间：循环内记录每个 shape 开始追加前的 prims.len()，
        // 循环后用「下一个 shape 的 start / 总长」补 end。空 shape（continue）自然
        // 得到 start==end 的空区间，无需在每个 continue 分支重复记账。
        let mut shape_starts: Vec<usize> = Vec::with_capacity(dl.shapes.len());
        for (_shape_i, s) in dl.shapes.iter().enumerate() {
            shape_starts.push(f.prims.len());
            if s.w <= 0.0 || s.h <= 0.0 {
                continue;
            }
            // transform:rotate：本节点所有图元（背景/阴影/渐变/边框/图片）绕盒中心旋转。
            // pending_rotate 由 quad/tex/gradient 构造时读取；每个绘制节点在此重设，
            // 提前 continue 的节点不产生图元，故不会泄漏到下一节点。
            f.pending_rotate = s.rotate;
            // 逐角圆角：gx_gpu SDF 只接受统一半径，当前以四角最大值作近似
            // （Web/Skia 端为原生逐角绘制）。corners=None 时与统一 s.radius 完全一致。
            let draw_radius = s.corners.map(|c| c.into_iter().fold(0.0f32, f32::max)).unwrap_or(s.radius);
            // 连续圆角：corner-style=continuous 时用 superellipse 指数 1.38（对齐
            // Web corner-shape: superellipse(1.38) 与 Skia cubic 近似）。默认 2.0。
            let corner_pow = if s.continuous { 1.38 } else { 2.0 };
            // transform:translate/scale：仿射几何变换，quad/tex/gradient 构造时
            // 烘焙进 rect（scale 绕盒中心、translate 平移），C ABI/无 transform
            // 节点保持 [0,0,1,1] 单位变换。scaleX/scaleY 非等比分量与等比
            // scale 相乘后作为 sx/sy 传入。本节点所有图元统一消费。
            f.pending_transform = [s.translate_x, s.translate_y, s.scale * s.scale_x, s.scale * s.scale_y];
            let clip = gx_gpu::clip_of(s.clip);
            // 与祖先 overflow 裁剪矩形求交；完全在外则跳过（与旧管线同口径）。
            let (rx, ry, rw, rh) = match clip_rect_xywh(s.clip, s.x, s.y, s.w, s.h) {
                Some(v) => v,
                None => continue,
            };
            if rw <= 0.0 || rh <= 0.0 {
                continue;
            }
            // box-shadow：多层半透明圆角矩形近似（与 Skia 端 paintShadow 同
            // 算法）；几何不裁（旧实现仅做剔除），溢出由 scissor/交集裁剪兜底。
            // 层数必须足够多：6 层时层间距 blur/6（blur=56 时约 9px），每层
            // 硬边叠加会形成肉眼可见的同心"靶环"台阶，阴影不柔和。24 层把
            // 间距降到 ~2.3px，剖面平滑递减且贴近高斯参照；alpha 系数 1.8
            // 保持不变即可维持与旧 6 层基本一致的总阴影深度。
            if let Some(sh) = &s.shadow {
                let base_a = if sh.color.3 > 0 {
                    sh.color.3 as f32
                } else {
                    90.0
                };
                const LAYERS: i32 = 24;
                for i in (1..=LAYERS).rev() {
                    let t = i as f32 / LAYERS as f32;
                    let expand = sh.spread + sh.blur * t;
                    let sx = s.x + sh.offset_x - expand;
                    let sy = s.y + sh.offset_y - expand;
                    let sw = s.w + 2.0 * expand;
                    let shh = s.h.max(1.0) + 2.0 * expand;
                    if sw <= 0.0 || shh <= 0.0 {
                        continue;
                    }
                    let a = (base_a * (1.0 - t) / LAYERS as f32 * 1.8).clamp(0.0, 255.0);
                    f.quad(
                        [sx, sy, sw, shh],
                        clip,
                        [sh.color.0 as f32, sh.color.1 as f32, sh.color.2 as f32, a],
                        draw_radius + expand,
                        0.0,
                    );
                }
            }
            if s.bg_present {
                // opacity 作用于元素整体：声明式 blink 动画采样后写进 st.opacity，
                // 此处按 alpha 淡入淡出（对齐 Skia paintElement / Web CSS opacity）。
                let a = (s.alpha.clamp(0.0, 1.0) * 255.0) as f32;
                f.quad_ex(
                    [rx, ry, rw, rh],
                    clip,
                    [s.bg.0 as f32, s.bg.1 as f32, s.bg.2 as f32, a],
                    draw_radius,
                    0.0,
                    corner_pow,
                );
            }
            // 通用 linear-gradient 背景：与 Go 桌面端 paintGradientBackgroundShader
            // 路径一致；GPU 端按 quad 尺寸求渐变线长度。
            if let Some(g) = &s.bg_gradient {
                if let Some(grad) = gradient_model(g, rw, rh) {
                    f.gradient([rx, ry, rw, rh], clip, draw_radius, grad);
                }
            }
            // CSS 背景图：background-image + size/position/repeat。画在纯色/渐变
            // 背景之上、img 原语之下。纹理按源指针跨帧常驻，与 img 共用上传通道。
            if let Some((pix, sz, pos, repeat)) = &s.bg_image {
                let iw = pix.width() as f32;
                let ih = pix.height() as f32;
                let (tw, th) = crate::background::tile_size(*sz, rw, rh, iw, ih);
                if tw > 0.0 && th > 0.0 {
                    let ox = crate::background::origin(pos.x, rw, tw);
                    let oy = crate::background::origin(pos.y, rh, th);
                    let (x0, x1, y0, y1) = match repeat {
                        crate::background::BgRepeat::None => (0, 0, 0, 0),
                        crate::background::BgRepeat::X => {
                            let (a, b) = crate::background::tile_range(ox, tw, rw);
                            (a, b, 0, 0)
                        }
                        crate::background::BgRepeat::Y => {
                            let (a, b) = crate::background::tile_range(oy, th, rh);
                            (0, 0, a, b)
                        }
                        crate::background::BgRepeat::Tile => {
                            let (a, b) = crate::background::tile_range(ox, tw, rw);
                            let (c, d) = crate::background::tile_range(oy, th, rh);
                            (a, b, c, d)
                        }
                    };
                    let logical = std::sync::Arc::as_ptr(pix) as u64;
                    let id = self.ensure_tex(
                        &mut f, logical, logical, pix.width(), pix.height(), true,
                        std::sync::Arc::new(pix.data().to_vec()), true,
                    );
                    let uv = [0.0, 0.0, iw, ih];
                    let a = (s.alpha.clamp(0.0, 1.0) * 255.0) as f32;
                    // 背景图必须裁剪到元素自身矩形：tile_range 故意多铺一圈
                    // （含负下标）以保证左上角有图可裁，溢出部分靠 scissor 裁掉。
                    // 原先只传祖先 overflow clip（无祖先时 [0,0,0,0] 不裁剪），
                    // 导致平铺图溢出元素边界（浏览器 CSS 严格裁到 padding box）。
                    // [rx,ry,rw,rh] 已是元素矩形 ∩ 祖先 clip 的交集，圆角由
                    // f.tex 的 radius 参数在 shader 内处理，与背景色 quad 同口径。
                    let bg_clip = [rx, ry, rw, rh];
                    for xi in x0..=x1 {
                        for yi in y0..=y1 {
                            let dst = [
                                rx + ox + xi as f32 * tw,
                                ry + oy + yi as f32 * th,
                                tw,
                                th,
                            ];
                            f.tex(dst, bg_clip, id, uv, draw_radius, a);
                        }
                    }
                }
            }
            // img 原语：解码按 src 缓存（image.rs），纹理按源指针跨帧常驻，
            // 只上传一次（旧管线每帧全屏上传，此处为净收益）。
            if let Some((pix, fit)) = &s.img {
                let (dst, uv) = fit_rect(
                    pix.width() as f32,
                    pix.height() as f32,
                    *fit,
                    rx,
                    ry,
                    rw,
                    rh,
                );
                if dst[2] > 0.0 && dst[3] > 0.0 {
                    let logical = std::sync::Arc::as_ptr(pix) as u64;
                    let id = self.ensure_tex(
                        &mut f,
                        logical,
                        logical,
                        pix.width(),
                        pix.height(),
                        true,
                        std::sync::Arc::new(pix.data().to_vec()),
                        true,
                    );
                    f.tex(dst, clip, id, uv, draw_radius, 1.0);
                }
            }
            // video 原语：ffmpeg 解码的当前帧，contain 缩放 + 圆角裁剪；
            // 新帧序号变化触发重上传（同帧不重传）。
            // 轻量路径关键：不依赖 emit 时快照进 DisplayList 的 s.video（display 复用
            // 时会停留在旧帧），而是按 video_id 现场取解码线程的最新帧。配合 prepare
            // 里视频新帧不置 frame_dirty，实现「只刷新视频纹理、不全量重建场景」。
            if !s.video_id.is_empty() {
                let logical = {
                    use std::collections::hash_map::DefaultHasher;
                    use std::hash::{Hash, Hasher};
                    let mut h = DefaultHasher::new();
                    s.video_id.hash(&mut h);
                    h.finish()
                };
                let live = crate::video::frame(&s.video_id)
                    .map(std::sync::Arc::new)
                    .or_else(|| s.video.clone());
                if let Some(vf) = live {
                let content = logical ^ crate::video::frame_seq().rotate_left(1);
                let id = self.ensure_tex(
                    &mut f,
                    logical,
                    content,
                    vf.w.max(1),
                    vf.h.max(1),
                    true,
                    vf.data.clone(), // 已是 Arc<Vec<u8>>，仅增引用计数，零拷贝
                    false,
                );
                let (dst, uv) =
                    fit_rect(vf.w as f32, vf.h as f32, ObjectFit::Contain, rx, ry, rw, rh);
                if dst[2] > 0.0 && dst[3] > 0.0 {
                    used_keys.push(content);
                    f.tex(dst, clip, id, uv, draw_radius, 1.0);
                }
                }
            }
            // canvas 原语：v2 位图命令流优先（持久位图 + 变换/混合/局部擦除），
            // 失败回退 v1 Op 列表（全量重放）。两者只走一条，避免重复绘制。
            // 坐标相对裁剪盒左上，与旧实现 paint(pm, ops, rx, ry) 落点一致。
            let cw = rw.max(1.0) as u32;
            let chh = rh.max(1.0) as u32;
            let mut drawn = false;
            if let Some(cmds) = &s.canvas_cmds {
                active_canvases.insert(s.canvas_id.clone());
                // v2：增量执行到持久位图，拿像素当纹理上传。
                // P1-2：content key 用 canvas_bitmap 的位图代数 revision——只有真正
                // 画了新命令才变。静止帧 revision 不变 ⇒ content key 稳定 ⇒ GPU
                // (id,key) 去重跳过上传；且不再每帧 O(W×H) hash 整幅像素。
                if let Some((bw, bh, pixels, revision)) = crate::canvas_bitmap::surface_pixels(
                    self.bitmap_store_id, &s.canvas_id, cmds, cw, chh,
                ) {
                    let logical = crate::util::canvas_bitmap_logical_key(&s.canvas_id);
                    let content = logical ^ revision.rotate_left(32);
                    let id = self.ensure_tex(
                        &mut f, logical, content, bw, bh, true, pixels.clone(), false,
                    );
                    used_keys.push(content);
                    f.tex(
                        [rx, ry, rw, rh], clip, id,
                        [0.0, 0.0, bw as f32, bh as f32], draw_radius, 1.0,
                    );
                    drawn = true;
                }
            }
            if !drawn {
                if let Some(ops) = &s.canvas {
                    // v1 兜底：全量重放到临时 Pixmap（现有行为，不回退）。
                    if let Some(mut tmp) = tiny_skia::Pixmap::new(cw, chh) {
                        crate::canvas::paint(&mut tmp, ops, 0.0, 0.0);
                        let logical = canvas_ops_key(ops);
                        let content = logical ^ self.rebuild_gen.rotate_left(32);
                        let id = self.ensure_tex(
                            &mut f, logical, content, cw, chh, true,
                            std::sync::Arc::new(tmp.data().to_vec()), false,
                        );
                        used_keys.push(content);
                        f.tex(
                            [rx, ry, rw, rh], clip, id,
                            [0.0, 0.0, cw as f32, chh as f32], draw_radius, 1.0,
                        );
                    }
                }
            }
            // 描边：内侧环（CSS border 语义，f309dc4 已统一 GPU/CPU 几何）。
            // border 颜色的 alpha 必须保留（如 #ffffff14 = 8% 发丝高光），并乘入
            // 节点整体 opacity；旧实现硬编码 255，把半透明高光画成纯白实线。
            if let Some((c, bw)) = s.border {
                let border_a = Self::border_draw_alpha(c.3, s.alpha);
                if border_a > 0.0 {
                    f.quad(
                        [rx, ry, rw, rh],
                        clip,
                        [c.0 as f32, c.1 as f32, c.2 as f32, border_a],
                        draw_radius,
                        bw,
                    );
                }
            }
            // 单边边框（RN 列表分隔线 / CSS border-top-color spinner）：索引 0..3 = top/right/bottom/left。
            // 有圆角时：改用带角度扇区的描边环，四边按对角线切分拼成完整圆角边框——
            // 这样 border-top-color + border-radius 画出的是圆弧而非方框（CSS spinner 语义）。
            // 无圆角时：保持矩形细条，零回归（RN 分隔线场景）。
            if let Some(edges) = s.edges {
                if let Some(sectors) = Self::edge_arc_sectors(draw_radius) {
                    for i in 0..4 {
                        let bw = edges[i].1;
                        if bw <= 0.0 { continue; }
                        let c = edges[i].0;
                        let a = Self::border_draw_alpha(c.3, s.alpha);
                        if a > 0.0 {
                            f.quad_arc(
                                [rx, ry, rw, rh], clip,
                                [c.0 as f32, c.1 as f32, c.2 as f32, a],
                                draw_radius, bw, sectors[i],
                            );
                        }
                    }
                } else {
                    let mut edge_quad = |ex: f32, ey: f32, ew: f32, eh: f32, c: (u8, u8, u8, u8)| {
                        if ew <= 0.0 || eh <= 0.0 {
                            return;
                        }
                        let a = Self::border_draw_alpha(c.3, s.alpha);
                        if a > 0.0 {
                            f.quad([ex, ey, ew, eh], clip, [c.0 as f32, c.1 as f32, c.2 as f32, a], 0.0, 0.0);
                        }
                    };
                    edge_quad(rx, ry, rw, edges[0].1, edges[0].0);                 // top
                    edge_quad(rx + rw - edges[1].1, ry, edges[1].1, rh, edges[1].0); // right
                    edge_quad(rx, ry + rh - edges[2].1, rw, edges[2].1, edges[2].0); // bottom
                    edge_quad(rx, ry, edges[3].1, rh, edges[3].0);                 // left
                }
            }
        }
        // shape 部分 prim 的总长：最后一个 shape 的区间终点。selection/scrollbar
        // prim 在此之后追加，不并入任何 shape 区间。
        let shape_prim_total = f.prims.len();
        // 三端统一 selection：选区背景矩形归属到对应文字段（Text 命令先画它再画字形）。
        // 区间是 rune 索引，用与 measure_text 一致的估算口径换算像素宽度。
        let mut sel_prim_ranges: Vec<Option<(usize, usize)>> = vec![None; dl.texts.len()];
        for (text_i, t) in dl.texts.iter().enumerate() {
            let Some(sel) = &t.selection else { continue };
            let (sx0, sx1) = selection_px_range(&t.text, sel.start, sel.end, t.size);
            if sx1 <= sx0 {
                continue;
            }
            let Some((rx, ry, rw, rh)) =
                clip_rect_xywh(t.clip, t.x + sx0, t.y, sx1 - sx0, t.size * 1.35)
            else {
                continue;
            };
            if rw <= 0.0 || rh <= 0.0 {
                continue;
            }
            let start = f.prims.len();
            f.quad(
                [rx, ry, rw, rh],
                gx_gpu::clip_of(t.clip),
                [
                    sel.bg.0 as f32,
                    sel.bg.1 as f32,
                    sel.bg.2 as f32,
                    sel.bg.3 as f32,
                ],
                0.0,
                0.0,
            );
            sel_prim_ranges[text_i] = Some((start, f.prims.len()));
        }
        // 苹果风格滚动条画在内容之上（overlay），作为独立尾段参与执行。
        let mut scrollbar_prim_range: Option<(usize, usize)> = None;
        if self.scrollbar_alpha > 0.01 {
            let a = (self.scrollbar_alpha * 0.55 * 255.0) as f32;
            let start = f.prims.len();
            for b in &dl.scrollbars {
                f.quad(
                    [b.x, b.thumb_y, SB_TRACK_W, b.thumb_h],
                    [0.0, 0.0, 0.0, 0.0],
                    [120.0, 120.0, 128.0, a],
                    SB_TRACK_W * 0.5,
                    0.0,
                );
            }
            if f.prims.len() > start {
                scrollbar_prim_range = Some((start, f.prims.len()));
            }
        }
        // 淘汰本帧未引用的非持久纹理（视频旧帧 / canvas 旧代）。
        let used: std::collections::HashSet<u64> = used_keys.into_iter().collect();
        self.tex_cache
            .retain(|k, e| e.persistent || used.contains(k));
        // P2-6：淘汰已从场景树移除的 canvas 节点的持久 Pixmap，避免内存常驻。
        // 静止帧 src=上一帧 display，仍含全部 canvas 节点，不会误淘汰活跃项。
        crate::canvas_bitmap::retain_active(self.bitmap_store_id, &active_canvases);
        // 用「下一个 shape 的 start / shape_prim_total」补每个 shape 的 end。
        // 末尾截在 selection 追加之前，selection/scrollbar 由各自区间单独寻址。
        let shape_prim_ranges: Vec<(usize, usize)> = shape_starts
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let e = shape_starts.get(i + 1).copied().unwrap_or(shape_prim_total);
                (s, e.max(s))
            })
            .collect();
        // 逻辑坐标 → 物理像素（hiDPI）。GpuFrame.w/h 保持物理尺寸供 cull/scissor。
        f.scale(self.scale);
        GpuFrameBuild {
            frame: f,
            shape_prim_ranges,
            sel_prim_ranges,
            scrollbar_prim_range,
        }
    }

    /// 事件驱动重绘：渲染完成后判断场景是否仍有"会随时间自行变化"的内容。
    /// 只有返回 true 时才继续 request_redraw；否则停止，直到下一帧/事件/新帧唤醒。
    /// 覆盖三类持续动画源：transition 动画、播放中的视频、滚动条淡入淡出过渡。
    pub fn needs_continuous_redraw(&self) -> bool {
        // 滚动惯性/橡皮筋回弹进行中
        if self.scroll_flings.values().any(|f| f.is_active()) {
            return true;
        }
        // transition 动画进行中
        if self.animator.is_active() {
            return true;
        }
        // 声明式周期动画（如 Editor 光标 blink）无外部事件唤醒，必须持续重绘。
        // 直接扫描常驻场景树，不依赖 apply 的调用时序。
        if self
            .scene
            .as_ref()
            .map(|s| crate::style::tree_has_animation(s))
            .unwrap_or(false)
        {
            return true;
        }
        // 视频正在播放：解码线程持续产出新帧，必须保持重绘调度。
        if crate::video::has_active() {
            return true;
        }
        // 滚动条淡出窗口（滚动后 0~1.7s）：prepare 每帧基于时间推进 alpha，
        // alpha 变化时置 need_rebuild 真正重绘（后 0.5s 淡出段有画面变化）。
        // 无外部定时器可用，前 1.2s 延迟段需靠此自驱动唤醒才能在 1.2s 时启动淡出；
        // 1.7s 后 alpha=0、条件转 false，停止重绘，不再永久空转。
        let has_bar = !self.display.scrollbars.is_empty();
        if has_bar
            && std::time::Instant::now()
                .duration_since(self.scrollbar_last_activity)
                .as_millis()
                < 1700
        {
            return true;
        }
        false
    }

    /// 帧准备（P4.6 present 线程化 + P4.7 文本随帧走）：布局/文本整形/GpuFrame
    /// 构建、TextArea 规格产出等 CPU 工作，**不触碰 surface、不执行 glyphon
    /// prepare**——acquire/encode/present 与 glyphon prepare/render/trim 都由
    /// 专用渲染线程执行（lib.rs present_loop），Fifo 背压的阻塞只落在渲染线程。
    /// 返回 None 表示无可提交内容（未建镜像树）。
    pub fn prepare(&mut self) -> Option<(gx_gpu::GpuFrame, FrameText)> {
        let Some(scene) = self.scene.as_ref() else {
            return None;
        };
        // Inspector 性能采样：start 放在确认有场景之后、一切 CPU 工作之前。
        // perf=None 时 now() 仍调用一次（~20ns），但这是唯一开销；后续 record
        // 是 is_none 判断，发布路径近乎零成本。
        let perf_start = std::time::Instant::now();
        // transition：按当前时间推进动画。动画进行中必须逐帧重算（插值值在变）。
        let now_ms = self.anim_origin.elapsed().as_millis();
        self.animator.set_now(now_ms);
        // 周期动画（blink）无外部事件唤醒：即使 transition 静止、frame_dirty=false，
        // 也必须把 animating 置位，让本帧进入 apply/重绘路径逐帧采样 opacity。
        let animating = self.animator.is_active() || crate::style::tree_has_animation(scene);
        // video 新帧：解码线程独立推进帧序号。关键优化——视频新帧不置 frame_dirty，
        // 避免为一只视频帧全量重建场景树（scene.clone + Taffy 布局 + DisplayList
        // 编译 + 文本整形），VidPeek 这类 300+ 节点页面每帧全量重建会把 CPU 吃满。
        // 视频纹理在 build_gpu_frame 里按 frame_seq 做 content key、并按 video_id
        // 现场取最新帧数据（见下方 video 分支），因此只要本帧调用了 build_gpu_frame
        // 就会自动刷新画面；播放中 needs_continuous_redraw() 恒 true 保证每帧 prepare，
        // 静止/暂停场景由 gx_window_draw 的 Wake 驱动单次重绘，画面都不会停在旧帧。
        let vseq = crate::video::frame_seq();
        if vseq != self.video_frame_seq {
            self.video_frame_seq = vseq;
        }
        // 滚动条淡入淡出：在 need_rebuild 判断之前基于当前时间推进 alpha。
        // 位置信号取上一帧 display 的首个滚动条（静止帧即最新滚动位置）。
        // 旧实现把整段计算放在 need_rebuild 分支内，滚动停手后 need_rebuild=false，
        // alpha 永远停在 1.0，淡出（idle 1200~1700ms）从不执行 → 滚动条永不淡出；
        // 同时 needs_continuous_redraw 仍按 idle<1700 请求重绘，形成纯空转。
        let bar_pos = self
            .display
            .scrollbars
            .first()
            .map(|b| b.thumb_y)
            .unwrap_or(0.0);
        let has_bar = !self.display.scrollbars.is_empty();
        let now = std::time::Instant::now();
        if has_bar && (bar_pos - self.scrollbar_last_top).abs() > 0.1 {
            self.scrollbar_last_top = bar_pos;
            self.scrollbar_last_activity = now;
        }
        let idle_ms = now.duration_since(self.scrollbar_last_activity).as_millis();
        let target_alpha = scrollbar_target_alpha(idle_ms, has_bar);
        // alpha 变化必须触发帧重建，否则 GpuFrame 的滚动条 quad 沿用旧 alpha。
        let alpha_changed = (target_alpha - self.scrollbar_alpha).abs() > 0.001;
        self.scrollbar_alpha = target_alpha;

        // Inspector 重绘闪烁：开关打开且有未过期闪烁块时，请求本帧重建以驱动
        // 淡出动画；淡出结束（无活跃块）后自动回到「无脏不绘制」，不制造常驻帧。
        // repaint=None（发布路径）或开关关闭时完全无副作用。
        if let Some(repaint) = self.repaint.as_ref() {
            if repaint.has_active(now) {
                self.frame_dirty = true;
            }
        }

        let need_rebuild =
            self.frame_dirty || animating || self.cached_areas_dirty || alpha_changed;

        self.viewport.update(
            &self.queue,
            Resolution {
                width: self.config.width,
                height: self.config.height,
            },
        );

        // 帧数据来源：重建帧用新 DisplayList，静止帧沿用上一帧
        // （纯数据构建，成本低；GPU 端 (id,key) 去重保证零纹理上传）。
        let src: DisplayList;
        if need_rebuild {
            // P1-2：重建代数只在真正重建帧时自增。旧实现放在 need_rebuild 之外
            // 每帧自增，导致 canvas content key 逐帧变化，GPU 纹理逐帧全量重传。
            self.rebuild_gen = self.rebuild_gen.wrapping_add(1);
            // —— 有变化 / 动画中：全量重算布局、GPU 帧数据、文本整形 ——
            // 伪状态样式：按当前 hover/focus/active 命中把对应子表覆盖进临时树。
            // 顺序很关键：必须先覆盖伪状态、再交 Animator 采样，这样 Animator 才能
            // 把 hover/active 的 bg/border 当作「动画目标值」逐帧插值，得到平滑渐变；
            // 旧实现先 apply 再覆盖伪状态，目标值绕过动画直接跳变（hover 生硬根因）。
            // 用一棵一次性临时树承接伪状态覆盖（不改常驻镜像树），Animator 再从它
            // 读 target 并产出自己的插值副本。disabled 由节点自身属性判定、优先级最高。
            let mut pseudo_tree = scene.clone();
            crate::style::apply_pseudo_state_inplace(
                &mut pseudo_tree,
                self.hovered_id.as_deref(),
                self.active_id.as_deref(),
                self.focused_id.as_deref(),
            );
            let mut styled = self.animator.apply(&pseudo_tree);
            // Inspector 实时属性覆盖：把编辑值打到临时树（在动画之后，确保覆盖
            // 动画采样值；在 group_opacity 之前，使 opacity 编辑参与组语义）。
            // 仅覆盖表非空时遍历一次树，发布路径为空 → 零开销。
            if !self.prop_overrides.is_empty() {
                // 只遍历被编辑的节点（find_nid_mut 按 nid 精准定位），未编辑节点零成本。
                for (&nid, patch) in &self.prop_overrides {
                    if let Some(node) = styled.find_nid_mut(nid) {
                        for (k, v) in patch {
                            node.props.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            // CSS opacity 组语义：祖先 opacity 作用于整棵子树（对齐 Skia/Web）。
            // 在临时树（含动画/伪状态结果）上把有效 alpha 累积写回每个节点，
            // 使 router 包装节点的 fade 能作用于子树页面；不污染常驻镜像树。
            crate::style::apply_group_opacity(&mut styled);
            // 布局在逻辑空间进行（CSS px 保持逻辑语义），坐标输出为逻辑像素；
            // 绘制/命中/文本随后按 self.scale 映射到物理 surface。
            let dl = DisplayList::from_scene(
                &styled,
                self.logical.0,
                self.logical.1,
                &mut self.layout_cache,
            );

            // 滚动条 alpha 已在 need_rebuild 判断之前统一推进（含淡出帧），
            // 这里只提交新帧数据；build_gpu_frame 读取 self.scrollbar_alpha 绘制。
            self.display = dl.clone();
            // 导出本帧实测尺寸供回流（无变化帧沿用上一帧，PublishMeasured 会去重）。
            self.pending_measured = dl.measured.clone();
            src = dl;

            // 字形增量复用（按稳定 node_id）：
            // glyphon 的 Buffer 只取决于 (文本, 字号)，与坐标/颜色无关。每帧按
            // dl.texts 的 node_id 查缓存：ID 与签名都在 → 直接复用；新 ID 或内容
            // 变了 → 只 shape 这一个；最后淘汰当前帧不再出现的 ID（滚出视口）。
            // 虚拟列表用 index 作 key、节点 ID 稳定，跨 item 边界时只有 1 个新 ID
            // 需要 shape，其余全部命中——比"整段签名一致才全复用"精确得多，且对
            // 任意内容变化帧都生效（不再限于纯滚动帧）。动画改的是坐标/颜色时
            // 签名不变可安全复用；若真改了字号/文本，签名变化会触发重新 shape。
            let (shaped_idx, evicted) = plan_glyphs(&src.texts, &self.glyph_cache);
            let shaped = shaped_idx.len();
            for i in shaped_idx {
                let t = &src.texts[i];
                let lh = if t.line_height > 0.0 {
                    t.line_height
                } else {
                    t.size * 1.35
                };
                let mut b = Buffer::new(&mut self.font_system, Metrics::new(t.size, lh));
                // 文本已在 emit 阶段按 wrap_text 折好并用 \n 连接；这里关闭
                // glyphon/cosmic 的自动折行，只按硬行绘制，保证与测量端行数一致。
                b.set_size(None, None);
                let attrs = match &t.family {
                    Some(f) => Attrs::new().family(Family::Name(f)),
                    None => Attrs::new().family(crate::util::default_text_family()),
                };
                // font-weight：cosmic-text 按字重挑字形（400=常规 / 700=粗体），
                // 与 Skia 的 FontStyleBold、Web 的 font-weight 数值语义对齐。
                let attrs = match t.weight {
                    Some(w) => attrs.weight(Weight(w as u16)),
                    None => attrs,
                };
                // letter-spacing：cosmic-text Attrs 以 EM 为单位，把像素间距换算成
                // spacing/size；与 measure_text 的 (n-1)×px 口径一致。
                let attrs = if t.letter_spacing != 0.0 && t.size > 0.0 {
                    attrs.letter_spacing(t.letter_spacing / t.size)
                } else {
                    attrs
                };
                if t.spans.is_empty() {
                    // 普通单色文字一次 shape。遮挡不再靠事后给字形打透明掩码——
                    // 绘制端按 z 分层交替画 quad/text，上层面板天然盖住下层文字
                    // （含半字边界），无需二次 shape 或字形几何判定。
                    b.set_text(&t.text, &attrs, Shaping::Advanced, None);
                } else {
                    // 统一渐变文字：按 ch 分段逐 span 着色。段内颜色编进 Attrs，
                    // glyphon 渲染时优先读 glyph.color_opt（见 text_render.rs:245）。
                    let styled: Vec<(&str, Attrs)> = t
                        .spans
                        .iter()
                        .map(|(seg, c)| {
                            (seg.as_str(), attrs.clone().color(Color::rgb(c.0, c.1, c.2)))
                        })
                        .collect();
                    b.set_rich_text(
                        styled,
                        &attrs,
                        Shaping::Advanced,
                        None,
                    );
                }
                // cosmic-text 0.19 的 set_text/set_rich_text 只写入文本不再即时
                // shape（0.12 带 font_system 参数会立即 shape），而 glyphon 0.12
                // 直接对 &Buffer 调 layout_runs()（不自动 shape）——不显式 shape
                // 则 layout_opt 全为 None，单行文本（按钮文字等）整体不可见。
                b.shape_until_scroll(&mut self.font_system, false);
                // 多行文本逐行对齐：glyphon 每行的 align 决定字形在行盒内的偏移
                // （基于真实字形宽度，对齐浏览器 text-align）。单行不走这里，
                // 仍用 emit 阶段按估算宽度算出的 x 平移，兼容既有定位口径。
                if t.multiline {
                    let align = match t.align {
                        1 => Align::Center,
                        2 => Align::Right,
                        _ => Align::Left,
                    };
                    let mut realigned = false;
                    for line in &mut b.lines {
                        realigned |= line.set_align(Some(align));
                    }
                    // ⚠️ set_align 会 reset_layout() 清空刚 shape 好的布局缓存
                    // （cosmic-text BufferLine::set_align 内部实现），必须在
                    // 之后重新 shape——否则 layout_opt 全为 None，glyphon 读到
                    // 零字形，多行文本整体不可见（实测踩坑：demo 折行文本
                    // "LIV\nE" / "operato\nr" / "CLEA\nR" 全部消失）。
                    if realigned {
                        b.shape_until_scroll(&mut self.font_system, false);
                    }
                }
                // 顺带导出逐 cluster 命中表（零额外 shaping，与绘制 buffer 同源）。
                let cluster_hit = crate::util::cluster_x_from_buffer(&b, &t.text);
                self.glyph_cache.insert(
                    t.id,
                    GlyphEntry {
                        sig: text_sig(t),
                        buffer: std::sync::Arc::new(b),
                        cluster_hit,
                    },
                );
            }
            for id in evicted {
                self.glyph_cache.remove(&id);
            }
            #[cfg(debug_assertions)]
            if shaped > 0 || shaped < src.texts.len() {
                eprintln!(
                    "[rust-backend] glyph reuse: {} reused, {} shaped",
                    src.texts.len().saturating_sub(shaped),
                    shaped
                );
            }
            // Inspector 重绘闪烁：在重建帧里 diff 本帧变化节点（几何/文本/动画）。
            // 仅当开关打开时才采集动画 nid（避免发布/关闭路径的 clone 开销）。
            if self.repaint.as_ref().map(|r| r.enabled()).unwrap_or(false) {
                let anim_nids = self.animator.active_nids().clone();
                if let Some(repaint) = self.repaint.as_mut() {
                    repaint.diff(&src.node_boxes, &src.texts, &anim_nids, now);
                }
            }
            self.frame_dirty = false;
            self.cached_areas_dirty = false;
        } else {
            src = self.display.clone();
        }

        // GpuFrame：GPU 形状纯数据（shadow/bg/渐变/纹理/描边/selection/滚动条），
        // 由 gx_gpu 的 GPU 管线执行；CPU 后端可接管同一份数据（打包期选型）。
        let build = self.build_gpu_frame(&src);
        let mut frame = build.frame;
        let shape_prim_ranges = build.shape_prim_ranges;
        let sel_prim_ranges = build.sel_prim_ranges;
        let scrollbar_prim_range = build.scrollbar_prim_range;

        // 从当前 DisplayList + 按 ID 缓存的 buffers 组装文本规格（有无变化都要
        // 做，因为每帧消费）。所有权化（Arc<Buffer>），随帧入队给 present 线程。
        // 坐标从逻辑空间 ×scale 映射到物理像素；TextArea.scale=dpr 让字形按
        // 字号×dpr 栅格化，高分屏清晰（dpr=1 时全部 no-op）。
        // glyphon prepare（顶点构建 + atlas 上传）**不在这里做**：旧实现它在
        // pump 线程执行而 render 在 present 线程，共享顶点缓冲 + pump 端
        // atlas.trim() 驱逐在途帧字形 → 文本时有时无（见 FrameText 文档）。
        // 现在载荷随帧走，present 线程 render_frame_text 内严格原子配对。
        let phys_w = (self.logical.0 * self.scale).round().max(1.0) as i32;
        let phys_h = (self.logical.1 * self.scale).round().max(1.0) as i32;
        let (specs, text_spec_map) = Self::build_text_specs(
            &self.glyph_cache,
            &self.display.texts,
            phys_w,
            phys_h,
            self.scale,
        );
        let mut text = FrameText {
            specs,
            segs: vec![], // 下方 apply overlay 后由 compile_exec 填充
        };
        // Inspector 蒙层：在场景图元之后追加暗化环/描边/角标/标签，保证盖在最上层。
        // 需 &mut self 以 shape 标签 buffer；此时 src 已 clone、frame/text 为局部变量，
        // 不存在与 scene/display 借用冲突。
        // 记录追加前的起点，用于把 overlay 的 prim/spec 编成最上层尾段。
        let tail_prim_start = frame.prims.len();
        let inspector_spec_start = text.specs.len();
        self.apply_inspector_overlay(&mut frame, &mut text);
        // Inspector 重绘闪烁：在场景 + 蒙层之后叠加绿色闪烁块（仅开关打开且有活跃块）。
        self.apply_repaint_overlay(&mut frame);
        let tail_prim_range = if frame.prims.len() > tail_prim_start {
            Some((tail_prim_start, frame.prims.len()))
        } else {
            None
        };
        // 把统一命令流编译成执行段序列（Paint Order 权威）。
        text.segs = Self::compile_exec(
            &self.display.commands,
            &shape_prim_ranges,
            &sel_prim_ranges,
            &text_spec_map,
            scrollbar_prim_range,
            tail_prim_range,
            inspector_spec_start,
            text.specs.len(),
        );
        // Inspector 性能采样（旁路）：记录本帧 CPU 耗时 / 图元数 / 文本数 / 是否重建。
        // 全部为只读数据，record 内部仅写环形缓冲，不触碰 scene、不请求重绘。
        if let Some(perf) = self.perf.as_mut() {
            perf.record(
                perf_start,
                frame.prims.len() as u32,
                text.specs.len() as u32,
                need_rebuild,
            );
        }
        // Inspector 内存采样（旁路、节流）：仅到期帧遍历场景树统计节点数并读 RSS。
        // 其余帧只做一次 due() 时间戳比较（~几 ns），不触碰 scene、不制造帧。
        self.sample_mem();
        Some((frame, text))
    }

    /// 把最近一次 prepare 所依据的 DisplayList 文本层导出为 CPUI 桥接文本规格。
    /// 与 `prepare()` 产出的 `GpuFrame` 同帧同源（都读 `self.display.texts`），
    /// 供 CPU 离屏后端用 CPUI 原生整形/字形光栅接管文本，保持与形状层一致的口径。
    ///
    /// 坐标：`TextDraw` 的 x/y/size/clip 是逻辑值，`gox_render_cpu::TextSpec::from_gx_top`
    /// 内部乘 `self.scale` 变物理，`y` 由顶部经 CPUI ascent 下移到基线。
    /// family 仅区分等宽栈（paint.rs 已把 monospace 栈归一到 "DejaVu Sans Mono"）。
    #[cfg(feature = "cpui")]
    pub fn cpu_text_specs(&self) -> Vec<gox_render_cpu::TextSpec> {
        let mono = |f: Option<&String>| {
            f.map(|s| s.to_ascii_lowercase().contains("mono")).unwrap_or(false)
        };
        self.display
            .texts
            .iter()
            .map(|t| {
                gox_render_cpu::TextSpec::from_gx_top(
                    t.x,
                    t.y,
                    t.text.clone(),
                    t.size,
                    t.weight,
                    mono(t.family.as_ref()),
                    t.color,
                    t.alpha,
                    t.clip,
                    self.scale,
                )
            })
            .collect()
    }

    /// 导出 Inspector 性能采样（最近 limit 帧 + 汇总）。未启用时返回空帧数组。
    /// 只读环形缓冲，不触碰场景树、不请求重绘。
    pub fn perf_json(&self, limit: usize) -> String {
        let Some(perf) = self.perf.as_ref() else {
            return r#"{"enabled":false,"summary":{"samples":0,"fps":0,"cpu_avg_ms":0,"cpu_max_ms":0,"prims_avg":0},"frames":[]}"#.into();
        };
        let frames: Vec<serde_json::Value> = perf.latest(limit).iter().map(|s| {
            serde_json::json!({
                "seq": s.seq,
                "cpu_ms": (s.cpu_ms * 100.0).round() / 100.0,
                "interval_ms": (s.interval_ms * 100.0).round() / 100.0,
                "prims": s.prims,
                "texts": s.texts,
                "rebuilt": s.rebuilt,
            })
        }).collect();
        let sum = perf.summary();
        serde_json::json!({
            "enabled": true,
            "summary": {
                "samples": sum.samples,
                "fps": (sum.fps * 10.0).round() / 10.0,
                "cpu_avg_ms": (sum.cpu_avg_ms * 100.0).round() / 100.0,
                "cpu_max_ms": sum.cpu_max_ms,
                "prims_avg": (sum.prims_avg * 10.0).round() / 10.0,
            },
            "frames": frames,
        }).to_string()
    }

    /// 采集一次内存样本（到期才真正采样）。双触发设计：
    /// - 帧驱动：`prepare()` 每帧调用，重绘中的应用按 500ms 节流自动采样；
    /// - 查询驱动：`mem_json` 导出前调用，静止窗口前端轮询时也能补样本——
    ///   否则「静止窗口不重绘 → prepare 不跑 → 内存面板无数据」。
    /// 发布路径 mem=None 时只做一次 is_some 短路，零开销。
    pub fn sample_mem(&mut self) {
        if self.mem.as_ref().map(|m| m.due()).unwrap_or(false) {
            let nodes = self.scene.as_ref().map(|s| s.count_nodes()).unwrap_or(0);
            if let Some(m) = self.mem.as_mut() {
                m.record(nodes);
            }
        }
    }

    /// 导出 Inspector 内存采样（最近 limit 个样本 + 汇总）。未启用返回 enabled:false。
    /// 只读环形缓冲，不遍历场景树、不请求重绘。
    pub fn mem_json(&self, limit: usize) -> String {
        let Some(mem) = self.mem.as_ref() else {
            return r#"{"enabled":false,"summary":{"samples":0},"samples":[]}"#.into();
        };
        let samples: Vec<serde_json::Value> = mem.latest(limit).iter().map(|s| {
            serde_json::json!({
                "seq": s.seq,
                "t_ms": s.t_ms,
                "rss_kb": s.rss_kb,
                "nodes": s.nodes,
            })
        }).collect();
        let sum = mem.summary();
        serde_json::json!({
            "enabled": true,
            "summary": {
                "samples": sum.samples,
                "rss_kb": sum.rss_kb,
                "rss_peak_kb": sum.rss_peak_kb,
                "rss_min_kb": sum.rss_min_kb,
                "rss_avg_kb": sum.rss_avg_kb,
                "nodes": sum.nodes,
                "nodes_peak": sum.nodes_peak,
                "rss_delta_kb": sum.rss_delta_kb,
            },
            "samples": samples,
        }).to_string()
    }

    /// 用指定 TextRenderer 绘制一段 specs（prepare → render 背靠背原子配对）。
    /// 关联函数（非 &mut self 方法）以便与 quad 分层绘制交替调用而不产生借用冲突。
    /// 层 i 使用独立实例（独立顶点缓冲），避免同 pass 多次 prepare 互相覆盖。
    fn render_text_layer(
        pass: &mut wgpu::RenderPass<'_>,
        renderer: &mut TextRenderer,
        specs: &[TextAreaSpec],
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        font_system: &mut FontSystem,
        atlas: &mut TextAtlas,
        viewport: &Viewport,
        swash_cache: &mut SwashCache,
    ) -> Result<(), String> {
        if specs.is_empty() {
            return Ok(());
        }
        let areas: Vec<TextArea> = specs
            .iter()
            .map(|s| TextArea {
                buffer: &s.buffer,
                left: s.left,
                top: s.top,
                scale: s.scale,
                bounds: s.bounds,
                default_color: s.color,
                custom_glyphs: &[],
            })
            .collect();
        renderer
            .prepare(device, queue, font_system, atlas, viewport, areas, swash_cache)
            .map_err(|e| e.to_string())?;
        let _ = renderer.render(atlas, viewport, pass);
        Ok(())
    }

    /// 兼容旧调用：单层绘制全部文本（layer 0）。新路径走 draw_frame。
    pub(crate) fn render_frame_text(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        text: &FrameText,
    ) -> Result<(), String> {
        Self::render_text_layer(
            pass, &mut self.text_renderer, &text.specs,
            &self.device, &self.queue, &mut self.font_system, &mut self.atlas,
            &self.viewport, &mut self.swash_cache,
        )?;
        // trim 只在全部 render 之后做：正在绘制/在途的帧引用的字形不会被驱逐。
        self.atlas.trim();
        Ok(())
    }

    /// 把统一命令流编译成可执行段序列（纯数据，无 GPU 依赖，可单测）。
    ///
    /// 规则：
    /// - 连续 Quad 命令合并为一个 Prim 段（它们的 prim 区间天然连续）；
    /// - 每个 Text 命令独占一个 Text 段：若该 text 有选区背景，先插一个 Prim 段
    ///   画选区，再画字形，保证「先背景后文字」且归属正确；
    /// - LayerEnd 只 flush 当前累积的 Prim 段（不再按固定 3 层分段，但边界仍
    ///   切断合并，避免跨层合批破坏遮挡）；
    /// - 每段分配独立 slot（实例槽位），从 0 递增，供执行端分配独立顶点缓冲。
    /// - scrollbar / inspector / repaint 的尾部 prim、以及 inspector 尾部 spec
    ///   作为末尾段追加，保证盖在最上层。
    #[allow(clippy::too_many_arguments)]
    fn compile_exec(
        commands: &[PaintCommand],
        shape_prim_ranges: &[(usize, usize)],
        sel_prim_ranges: &[Option<(usize, usize)>],
        text_spec_map: &[Option<usize>],
        scrollbar_prim_range: Option<(usize, usize)>,
        tail_prim_range: Option<(usize, usize)>,
        inspector_spec_start: usize,
        total_specs: usize,
    ) -> Vec<ExecSeg> {
        let mut segs = Vec::new();
        let mut slot = 0usize;
        // 累积连续 Quad 的 prim 区间（start=首段起点，end=末段终点）。
        let mut pending_prim: Option<(usize, usize)> = None;
        let flush_prim = |segs: &mut Vec<ExecSeg>, slot: &mut usize, p: Option<(usize, usize)>| {
            if let Some((s, e)) = p {
                if e > s {
                    segs.push(ExecSeg::Prim { start: s, end: e, slot: *slot });
                    *slot += 1;
                }
            }
        };
        for cmd in commands {
            match *cmd {
                PaintCommand::Quad(i) => {
                    if let Some((s, e)) = shape_prim_ranges.get(i).copied() {
                        if e > s {
                            pending_prim = Some(match pending_prim {
                                Some((ps, _)) => (ps, e),
                                None => (s, e),
                            });
                        }
                    }
                }
                PaintCommand::Text(i) => {
                    // 文字前先 flush 累积的 Prim 段，保证 quad 在文字之前。
                    flush_prim(&mut segs, &mut slot, pending_prim.take());
                    // 选区背景作为独立 Prim 段，紧邻本段文字之前。
                    let sel = sel_prim_ranges.get(i).copied().flatten();
                    if let Some((s, e)) = sel {
                        if e > s {
                            segs.push(ExecSeg::Prim { start: s, end: e, slot });
                            slot += 1;
                        }
                    }
                    // 字形段：每个 text 独占，slot 独立。
                    if let Some(spec_i) = text_spec_map.get(i).copied().flatten() {
                        // 选区背景已作为独立 Prim 段插入其前，这里只画字形。
                        segs.push(ExecSeg::Text { start: spec_i, end: spec_i + 1, slot });
                        slot += 1;
                    }
                }
                PaintCommand::LayerEnd => {
                    // 层边界切断 Prim 合并（保持层内 quad 与该层文字的相对顺序）。
                    flush_prim(&mut segs, &mut slot, pending_prim.take());
                }
            }
        }
        // scan end：冲刷尾部累积的 prim，再追加 scrollbar/inspector 尾段。
        if let Some((s, e)) = pending_prim {
            if e > s {
                segs.push(ExecSeg::Prim { start: s, end: e, slot });
                slot += 1;
            }
        }
        for tail in [scrollbar_prim_range, tail_prim_range].into_iter().flatten() {
            let (s, e) = tail;
            if e > s {
                segs.push(ExecSeg::Prim { start: s, end: e, slot });
                slot += 1;
            }
        }
        if inspector_spec_start < total_specs {
            segs.push(ExecSeg::Text { start: inspector_spec_start, end: total_specs, slot });
        }
        segs
    }

    /// 惰性扩展实例池到 n 个 slot（slot 0 用 self.gpu / self.text_renderer，
    /// slot k≥1 用 layer_gpus[k-1] / layer_text_renderers[k-1]）。
    /// 每个 slot 独占顶点缓冲：wgpu/glyphon 同 pass 多次写同一缓冲会互相覆盖。
    fn ensure_instances(&mut self, n: usize) {
        while self.layer_gpus.len() + 1 < n {
            let g = gx_gpu::QuadGpu::new(self.device.clone(), self.queue.clone(), self.config.format);
            self.layer_gpus.push(g);
        }
        while self.layer_text_renderers.len() + 1 < n {
            let r = TextRenderer::new(&mut self.atlas, &self.device, MultisampleState::default(), None);
            self.layer_text_renderers.push(r);
        }
    }

    /// 执行段需要的最大 slot 数（段数上界 = slot 数上界）。
    fn seg_slot_count(text: &FrameText) -> usize {
        text.segs.iter().map(|s| match *s {
            ExecSeg::Prim { slot, .. } | ExecSeg::Text { slot, .. } => slot + 1,
        }).max().unwrap_or(1)
    }

    /// 在 begin_render_pass **之前**调用：为所有用到的 QuadGpu slot 预写
    /// screen uniform（像素→NDC 视口尺寸）。
    ///
    /// queue.write_buffer 在 pass 录制期间发出的写无法保证被当前 pass 看到
    /// （DX12/WARP 实测 shader 读到 0 → quad 全被裁掉，只剩背景色）。每个
    /// QuadGpu 有独立 screen_buf，必须逐个预写。
    pub(crate) fn prepare_layers(&mut self, frame: &gx_gpu::GpuFrame, text: &FrameText) {
        let n = Self::seg_slot_count(text);
        self.ensure_instances(n);
        self.gpu.prepare_screen(frame);
        for g in self.layer_gpus.iter() {
            g.prepare_screen(frame);
        }
    }

    /// 按统一命令流编译出的执行段序列绘制整帧：每段用独立实例，严格按
    /// Paint Order 执行。Prim 段（quad/image/svg/selection/scrollbar）由独立
    /// QuadGpu 绘制；Text 段先复位 scissor（glyphon 不设 scissor），再由独立
    /// TextRenderer 画字形。段按 emit 顺序交错，上层 quad 天然遮挡下层文字，
    /// 不再需要事后透明掩码补丁。
    pub(crate) fn draw_frame(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        frame: &gx_gpu::GpuFrame,
        text: &FrameText,
    ) -> Result<(), String> {
        let n = Self::seg_slot_count(text);
        // 惰性创建实例（按实际段数扩展，首帧后复用）。
        self.ensure_instances(n);
        for seg in &text.segs {
            match *seg {
                ExecSeg::Prim { start, end, slot } => {
                    if slot == 0 {
                        self.gpu.draw_range(pass, frame, start, end);
                    } else {
                        self.layer_gpus[slot - 1].draw_range(pass, frame, start, end);
                    }
                }
                ExecSeg::Text { start, end, slot, .. } => {
                    if start >= end {
                        continue;
                    }
                    // 文字 overflow 裁剪：段内所有 spec 的 clip 求交后设 GPU scissor，
                    // 让 glyphon 的 draw 被硬件像素级裁剪（它自身不设 scissor，状态
                    // 沿用本 pass）。quad 段各自通过 draw_range 设/复位 scissor，故这里
                    // 必须显式按文字 clip 重设，不能复位全屏——否则 overflow 容器内
                    // 的文字会探出边界（字形级 TextBounds 剔除带 padding，做不到硬裁）。
                    let seg_clip = text.specs[start..end].iter().fold(
                        None::<(f32, f32, f32, f32)>,
                        |acc, s| clip_intersect(acc, s.clip),
                    );
                    let (sx, sy, sw, sh) =
                        text_clip_scissor(seg_clip, self.scale, frame.w, frame.h);
                    pass.set_scissor_rect(sx, sy, sw, sh);
                    let specs = &text.specs[start..end];
                    if slot == 0 {
                        Self::render_text_layer(
                            pass, &mut self.text_renderer, specs,
                            &self.device, &self.queue, &mut self.font_system, &mut self.atlas,
                            &self.viewport, &mut self.swash_cache,
                        )?;
                    } else {
                        Self::render_text_layer(
                            pass, &mut self.layer_text_renderers[slot - 1], specs,
                            &self.device, &self.queue, &mut self.font_system, &mut self.atlas,
                            &self.viewport, &mut self.swash_cache,
                        )?;
                    }
                }
            }
        }
        // 收尾复位全屏：draw_range 自身已按批次设/复位 scissor，这里兜底保证
        // 以 Text 段结束的帧不把裁剪状态泄漏给 pass 的后续使用（如 inspector/清屏）。
        pass.set_scissor_rect(0, 0, frame.w.max(1), frame.h.max(1));
        self.atlas.trim();
        Ok(())
    }

    /// glyphon 0.9 的 TextBounds 是**绝对屏幕坐标**：physical_glyph.x/y 已含
    /// text_area.left/top，prepare 用 `x > bounds_max` 直接剔除字形。
    /// 旧实现写成相对 left/top 的偏移（cx-t.x），导致 overflow 容器内的文本
    /// （文件名/代码/路径）bounds 数值很小，绝对坐标的 glyph 全被剔除——仅
    /// 全屏 clip 的菜单幸存。抽成纯函数便于回归测试锁定坐标系语义。
    fn compute_text_bounds(
        clip: Option<(f32, f32, f32, f32)>,
        win_w: i32,
        win_h: i32,
        scale: f32,
    ) -> TextBounds {
        let pad = 20.0 * scale;
        match clip {
            Some((cx, cy, cw, ch)) => TextBounds {
                left: ((cx * scale) - pad) as i32,
                top: ((cy * scale) - pad) as i32,
                right: ((cx + cw) * scale + pad) as i32,
                bottom: ((cy + ch) * scale + pad) as i32,
            },
            None => TextBounds {
                left: (-pad) as i32,
                top: (-pad) as i32,
                right: (win_w as f32 * scale + pad) as i32,
                bottom: (win_h as f32 * scale + pad) as i32,
            },
        }
    }

    /// 从当前 DisplayList + 按 ID 缓存的 buffers 组装所有权化文本规格。
    /// 返回 TextAreaSpec（buffer 为 Arc）而非 glyphon::TextArea：TextArea 内含
    /// `&Buffer` 借用，无法随帧入队跨线程；present 线程据此重建 TextArea。
    fn build_text_specs(
        glyphs: &std::collections::HashMap<u64, GlyphEntry>,
        texts: &[crate::paint::TextDraw],
        win_w: i32,
        win_h: i32,
        scale: f32,
    ) -> (Vec<TextAreaSpec>, Vec<Option<usize>>) {
        let mut specs = Vec::with_capacity(texts.len());
        // text_i → spec 索引；缺字形被跳过的项为 None。执行段据此精确定位文字。
        let mut text_spec_map: Vec<Option<usize>> = vec![None; texts.len()];
        for (text_i, t) in texts.iter().enumerate() {
            let Some(b) = glyphs.get(&t.id).map(|e| e.buffer.clone()) else {
                continue; // 理论上不会发生；防御性跳过缺字形的项
            };
            text_spec_map[text_i] = Some(specs.len());
                // 逻辑坐标 → 物理像素：left/top/bounds 均在物理空间。
                // glyphon 内部按 scale 放大字形栅格化与相对位移，buffer 保持逻辑字号。
                let left = t.x * scale;
                // 单行文字基线对齐 web/CSS：Rust 默认 line-height=1.35×size，
                // web normal≈1.2×size，字形同源后残余行盒差异约 0.05×size。
                // 仅对真正单行的文字（buffer 实际只有 1 行）做纯绘制层上移校准，
                // 不改布局/测量口径；多行文字的行距差异属布局语义，偏移无效。
                // 用 buffer.lines.len() 而非 t.multiline：后者是 emit 折行标志，
                // 不反映 "\n" 显式换行等实际多行情形（padding 场景即因此被误判）。
                let baseline_calib = web_baseline_calib(b.lines.len(), t.size, scale);
                let top = t.y * scale - baseline_calib;
                let bounds = Self::compute_text_bounds(t.clip, win_w, win_h, scale);
                specs.push(TextAreaSpec {
                    buffer: b,
                    left,
                    top,
                    scale,
                    bounds,
                    // opacity（含声明式 blink 采样）作用于文字 alpha，对齐 Skia/Web。
                    // glyphon 颜色为 pre-multiplied，按 alpha 缩放三通道。
                    color: {
                        let a = t.alpha.clamp(0.0, 1.0);
                        Color::rgba(
                            (t.color.0 as f32 * a) as u8,
                            (t.color.1 as f32 * a) as u8,
                            (t.color.2 as f32 * a) as u8,
                            (a * 255.0) as u8,
                        )
                    },
                    clip: t.clip,
                });
        }
        (specs, text_spec_map)
    }

    /// 求文本节点 nid 沿祖先链最近的「编辑器行」节点 nid（带 data-line 的 gx-editor-row）。
    /// 普通 Text / 单行 Input 文本没有该祖先，返回 0；core 据此拒绝跨编辑器/跨节点的
    /// 字级命中结果参与编辑器光标定位（Editor 的 NodeID+CharIndex 归属绑定）。
    fn editor_row_owner_nid(&self, nid: u64) -> u64 {
        fn walk(n: &crate::scene::SceneNode, target: u64, owner: u64) -> Option<u64> {
            // 沿路径记录最近的 data-line 祖先；到目标节点时带回其所属行节点 nid。
            let cur_owner = if n.props.contains_key("data-line") { n.nid } else { owner };
            if n.nid == target {
                return Some(cur_owner);
            }
            for c in &n.children {
                if let Some(v) = walk(c, target, cur_owner) {
                    return Some(v);
                }
            }
            None
        }
        self.scene
            .as_ref()
            .and_then(|root| walk(root, nid, 0))
            .unwrap_or(0)
    }

    /// 字级命中：给定点击坐标，找包含该点的最小文本节点，用其逐 cluster 实测
    /// 边界二分出「点到第几个字」的 rune 列。
    /// 返回 (文本节点 nid, rune 列, 所属编辑器行节点 nid)。
    /// 第三项由 editor_row_owner_nid 沿祖先求出；0 表示命中文本不属于任何编辑器行
    /// （普通 Text / 单行 Input），core 不得把它的字级列用到编辑器光标定位。
    ///
    /// 文本节点即 display.texts 里的 TextDraw（编辑器每行一个 gx-code-line span，
    /// 单行输入框一个文本段），命中表在 shape 时顺带导出、与绘制同源。
    /// 回传 rune 列而非 cluster 序号：emoji(ZWJ) 一个 cluster 占多 rune，
    /// 只有 rune 列能直接作为 core 光标/选区位置，避免 emoji 之后整体错位。
    /// 命中失败返回 None，core 回退旧的两档估算路径。
    pub fn hit_char_index(&self, x: f32, y: f32) -> Option<(u64, i32, u64)> {
        // best 额外保存命中文本节点的 top（t.y），供选行时把屏幕 y 换成 Buffer 内局部 y。
        let mut best: Option<(f32, f32, f32, u64, &crate::util::ClusterHitTable)> = None;
        for t in &self.display.texts {
            let entry = match self.glyph_cache.get(&t.id) {
                Some(e) => e,
                None => continue,
            };
            let hit = &entry.cluster_hit;
            if hit.lines.is_empty() {
                continue; // 未测量或空文本
            }
            let tw = hit.max_width();
            if tw <= 0.0 {
                continue;
            }
            // 矩形命中高度用命中表的实测总高（最后一行 top+height），比按 \n 数估算准；
            // 极端占位表（无行高）回退到行高×\n 行数。
            let mut th = hit.total_height();
            if th <= 0.0 {
                let line_h = if t.line_height > 0.0 { t.line_height } else { t.size * 1.35 };
                let lines = t.text.as_bytes().iter().filter(|&&b| b == b'\n').count() + 1;
                th = line_h * lines as f32;
            }
            // 矩形命中：文本节点的左/上由 TextDraw 给出（逻辑坐标）。
            if x < t.x || x > t.x + tw || y < t.y || y > t.y + th {
                continue;
            }
            let area = tw * th;
            if best.as_ref().map_or(true, |(ba, _, _, _, _)| area < *ba) {
                best = Some((area, t.x, t.y, t.id, hit));
            }
        }
        let (_, left, top, nid, hit) = best?;
        let local_x = (x - left).max(0.0);
        // 先用点击 y 命中视觉行，再只在该行的 xs 上二分——多行时各行 x 都从行首
        // 起算，绝不能把多行的 x 混在一个数组里二分（旧实现的非单调 bug）。
        let local_y = y - top;
        let line = hit.line_at_y(local_y)?;
        let cluster = crate::util::cluster_pick_x(&line.xs, local_x);
        let rune_col = line.rune_cols.get(cluster).copied().unwrap_or(0);
        let owner_nid = self.editor_row_owner_nid(nid);
        Some((nid, rune_col, owner_nid))
    }

    pub fn hit_click(&self, x: f32, y: f32) -> Option<InputEvent> {
        // SVG 精确拾取优先：若点落在带 ID 图的 SVG img 图元内，用像素颜色反查
        // data-path-id，并把 node_id 指向 SVG 节点（事件挂在该节点），让桥接层
        // 把 path_id 写入 SyntheticEvent 供业务 handler 区分点中的图元。
        if let Some((nid, _elem_id, path_id)) = self.display.hit_svg(x, y) {
            let ev = self
                .display
                .hitboxes
                .iter()
                .find(|h| h.4 == nid)
                .map(|h| h.5.clone())
                .unwrap_or_else(|| "onClick".into());
            return Some(InputEvent {
                kind: "click".into(),
                node_id: nid.to_string(),
                event: ev,
                x,
                y,
                path_id,
                ..Default::default()
            });
        }
        self.display
            .hit(x, y)
            .map(|(_, _, _, _, id, ev, _, ..)| InputEvent {
                kind: "click".into(),
                node_id: id.to_string(),
                event: ev.clone(),
                text: String::new(),
                x,
                y,
                mods: String::new(),
                ..Default::default()
            })
    }

    /// 当前逻辑尺寸（provider 实时查询——resize/缩放变化立即反映）。
    fn provider_logical(&self) -> (f32, f32) {
        self.provider.logical_size()
    }

    /// GPU 离屏导出：最近一帧全节点布局盒 (x, y, w, h, nid)。
    /// 与 debug_boxes_json 同源（display.node_boxes），但不带 label/class 等
    /// 文本字段——probe 只需按 nid 反查绝对坐标。供 gx_offscreen_node_boxes
    /// C ABI 序列化，让 GPU 离屏的位置断言与 Skia CPU 观测面一致。
    pub fn display_node_boxes(&self) -> &[(f32, f32, f32, f32, u64)] {
        &self.display.node_boxes
    }

    /// Android 命中框导出：全节点布局盒（scan 全树，含编辑器行等静态节点），
    /// 并按 nid 合并 hitboxes 里的祖先 overflow 裁剪盒与 cursor 属性。
    ///
    /// 语义对齐旧 Skia 后端 hitAppend：每个节点一个矩形（pointer-events:none
    /// 的交互节点跳过），带 CSS 继承裁剪盒。这样 Android 后端可用 V2 同源布局
    /// 结果构造 gxscene.HitBox，去掉整棵场景树的 CPU 光栅化（skia 依赖）。
    /// 输出 JSON：{"boxes":[[x,y,w,h,nid,clipX,clipY,clipW,clipH,hasClip,cursor],...]}。
    pub fn android_hit_boxes_json(&self) -> String {
        #[derive(serde::Serialize)]
        struct HitJson {
            boxes: Vec<serde_json::Value>,
        }
        // 按 nid 索引交互节点的裁剪盒（Option<(x,y,w,h)>）与 cursor。
        // hitboxes 元素：(x,y,w,h,nid,event,is_overlay,clip,cursor)。
        let mut clip_by_nid: std::collections::HashMap<u64, (f32, f32, f32, f32)> =
            std::collections::HashMap::new();
        let mut cursor_by_nid: std::collections::HashMap<u64, String> =
            std::collections::HashMap::new();
        let mut pe_none_nids: std::collections::HashSet<u64> = std::collections::HashSet::new();
        for hb in &self.display.hitboxes {
            if let Some((cx, cy, cw, ch)) = hb.7 {
                clip_by_nid.insert(hb.4, (cx, cy, cw, ch));
            }
            if !hb.8.is_empty() {
                cursor_by_nid.entry(hb.4).or_insert_with(|| hb.8.clone());
            }
        }
        // pointer-events:none 的交互节点在 hitboxes 里被跳过；这里从 scene 反查
        // 其 props 补记 nid，使全节点盒也能跳过自身命中（后代仍保留）。
        if let Some(scene) = &self.scene {
            fn walk_pe(scene: &crate::scene::SceneNode, out: &mut std::collections::HashSet<u64>) {
                if scene
                    .props
                    .get("pointer-events")
                    .map(|s| s.trim().eq_ignore_ascii_case("none"))
                    .unwrap_or(false)
                {
                    out.insert(scene.nid);
                }
                for c in &scene.children {
                    walk_pe(c, out);
                }
            }
            walk_pe(scene, &mut pe_none_nids);
        }

        let mut boxes = Vec::with_capacity(self.display.node_boxes.len());
        for &(x, y, w, h, nid) in &self.display.node_boxes {
            if pe_none_nids.contains(&nid) {
                continue;
            }
            let (cx, cy, cw, ch, has_clip) = match clip_by_nid.get(&nid) {
                Some(&(cx, cy, cw, ch)) => (cx, cy, cw, ch, true),
                None => (0.0, 0.0, 0.0, 0.0, false),
            };
            let cursor = cursor_by_nid.get(&nid).cloned().unwrap_or_default();
            boxes.push(serde_json::json!([
                x, y, w, h, nid.to_string(),
                cx, cy, cw, ch, has_clip, cursor
            ]));
        }
        serde_json::to_string(&HitJson { boxes }).unwrap_or_default()
    }

    /// GPU 离屏导出：最近一帧文字绘制指令数。供 probe Trace 观测面投影，
    /// 等价 Skia DrawLog 里的 text 指令计数（验证文字确实进入绘制管线）。
    pub fn display_text_count(&self) -> usize {
        self.display.texts.len()
    }

    /// E2E 调试导出：最近一帧全部命中框（x/y/w/h + label/testid/kind）+ 窗口
    /// 逻辑尺寸。label 取 props["label"] > 自身 text > 首个子孙 text（与旧
    /// skia 装配层 nodeLabel 同语义）；kind 取节点 kind。JSON 一次性序列化，
    /// 供 gx_window_debug_info C ABI 直接透传。
    pub fn debug_boxes_json(&self) -> String {
        #[derive(serde::Serialize)]
        struct BoxJson {
            /// 节点整数 id（inspector 联动时传给 gx_window_inspector_set）。
            nid: u64,
            label: String,
            testid: String,
            kind: String,
            class: String,
            #[serde(rename = "data-line")]
            data_line: String,
            x: f32,
            y: f32,
            w: f32,
            h: f32,
            /// 盒模型四边 [top,right,bottom,left]（逻辑像素），供 Inspector
            /// 画分层色块 / Computed 面板。无数据为 [0,0,0,0]。
            padding: [f32; 4],
            border: [f32; 4],
            margin: [f32; 4],
            /// 节点完整属性（Inspector 属性面板可编辑）。用 BTreeMap 保证顺序稳定。
            props: std::collections::BTreeMap<String, String>,
        }
        #[derive(serde::Serialize)]
        struct DebugInfo {
            win_w: f32,
            win_h: f32,
            boxes: Vec<BoxJson>,
        }
        fn label_of(n: &crate::scene::SceneNode) -> String {
            if let Some(v) = n.props.get("label") {
                if !v.is_empty() {
                    return v.clone();
                }
            }
            if !n.text.is_empty() {
                return n.text.clone();
            }
            for c in &n.children {
                let s = label_of(c);
                if !s.is_empty() {
                    return s;
                }
            }
            String::new()
        }
        fn find<'a>(
            root: &'a crate::scene::SceneNode,
            nid: u64,
        ) -> Option<&'a crate::scene::SceneNode> {
            fn walk<'a>(
                n: &'a crate::scene::SceneNode,
                nid: u64,
            ) -> Option<&'a crate::scene::SceneNode> {
                if n.nid == nid {
                    return Some(n);
                }
                for c in &n.children {
                    if let Some(f) = walk(c, nid) {
                        return Some(f);
                    }
                }
                None
            }
            walk(root, nid)
        }
        let (win_w, win_h) = self.provider_logical();
        let scene = self.scene.as_ref();
        // 盒模型按 nid 索引（与 node_boxes 平行采集）。
        let model_by_nid: std::collections::HashMap<u64, &crate::inspector_overlay::BoxModel> =
            self.display.node_box_models.iter().map(|(n, bm)| (*n, bm)).collect();
        let zero = [0.0f32; 4];
        // 数据源：全节点布局盒（node_boxes，scan 全树收集）而非 hitboxes——
        // hitboxes 只登记带 on* 事件的交互节点，编辑器行等静态节点反查不到，
        // E2E 的点击定位/选区命中会整体失效。
        let boxes: Vec<BoxJson> = self
            .display
            .node_boxes
            .iter()
            .filter_map(|&(x, y, w, h, nid)| {
                let node = scene.and_then(|sc| find(sc, nid));
                node.map(|n| {
                    let bm = model_by_nid.get(&nid).copied();
                    BoxJson {
                        nid,
                        label: label_of(n),
                        testid: n.props.get("testid").cloned().unwrap_or_default(),
                        kind: if n.kind.is_empty() {
                            format!("{:?}", n.typ)
                        } else {
                            n.kind.clone()
                        },
                        class: n.props.get("class").cloned().unwrap_or_default(),
                        data_line: n.props.get("data-line").cloned().unwrap_or_default(),
                        x,
                        y,
                        w,
                        h,
                        padding: bm.map(|b| b.padding).unwrap_or(zero),
                        border: bm.map(|b| b.border).unwrap_or(zero),
                        margin: bm.map(|b| b.margin).unwrap_or(zero),
                        // 合并运行时覆盖表：让属性面板反映编辑后的实际生效值。
                        props: {
                            let mut p = n.props.clone();
                            if let Some(ov) = self.prop_overrides.get(&nid) {
                                p.extend(ov.iter().map(|(k, v)| (k.clone(), v.clone())));
                            }
                            p.into_iter().collect()
                        },
                    }
                })
            })
            .collect();
        serde_json::to_string(&DebugInfo {
            win_w,
            win_h,
            boxes,
        })
        .unwrap_or_default()
    }

    /// 查节点 CSS cursor 属性（hover 悬停切系统光标形状）。
    /// 命中节点自身未声明时向上层找——cursor 是 CSS 继承属性，容器声明
    /// "pointer" 其子文本也应是手型。找不到返回 None（默认箭头）。
    pub fn node_cursor(&self, id: &str) -> Option<String> {
        if let Some(scene) = &self.scene {
            // 命中节点 → 根的祖先链；沿链找第一个声明 cursor 的（CSS 继承语义）。
            for node in scene.find_ancestors(id) {
                if let Some(c) = node.props.get("cursor") {
                    if !c.is_empty() {
                        return Some(c.clone());
                    }
                }
            }
        }
        None
    }

    /// 滚轮路由（渲染端自治，同 web 端浏览器职责）：把 dy*lineH 像素滚进
    /// 光标下最近的 overflow:auto/scroll 容器（scroll-top 夹紧写回 + request_redraw）。
    /// 返回 true 表示已处理（不回传 Go）；光标在编辑器区（class gx-editor）或无
    /// 可滚动容器时返回 false，由 lib.rs 决定是否回传 wheel 事件。
    ///
    /// 关键修复：容器几何取自 `display.node_boxes`（全节点布局盒，含无事件的
    /// 静态 div），而非 `display.hitboxes`。hitbox 只为带 `on*` 事件的节点生成，
    /// 而 overflow:auto 容器通常是无事件 div——旧实现在此 find 失败直接 return
    /// false，导致剧集区/侧栏滚轮完全无反应。node_boxes 是未施加 scroll 偏移的
    /// 布局坐标，故内容底边计算无需再加回 cur。
    pub fn scroll_container_at(&mut self, x: f32, y: f32, delta_px: f32) -> bool {
        use crate::scene::SceneNode;
        let scene = match self.scene.as_ref() {
            Some(s) => s,
            None => return false,
        };
        // 一次性收集每个 nid 的 (overflow, class) 与父链接，供纯函数判定。
        let mut meta: std::collections::HashMap<u64, crate::paint::ScrollNodeMeta> =
            std::collections::HashMap::new();
        let mut parent: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
        collect_scroll_meta(scene, 0, &mut meta, &mut parent);
        let Some((container_nid, box_y, box_h, max_scroll)) =
            crate::paint::scroll_geometry_from_boxes(
                &self.display.node_boxes,
                &meta,
                &parent,
                x,
                y,
            )
        else {
            return false;
        };
        let cur = scene
            .find_ancestors(&container_nid.to_string())
            .into_iter()
            .next()
            .and_then(|n| n.props.get("scroll-top"))
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(0.0);
        drop(scene);
        // 滚动惯性：取或建该容器的物理状态，注入滚轮冲量。时间基准与 animator
        // 共用 anim_origin（秒），保证 tick 与 kick 同一时钟。
        let now_s = self.anim_origin.elapsed().as_secs_f64();
        let display = {
            let flings = &mut self.scroll_flings;
            let f = flings
                .entry(container_nid)
                .or_insert_with(|| crate::scroll_physics::ScrollFling::new(cur, 0.0, max_scroll, box_h, now_s));
            f.set_bounds(0.0, max_scroll, box_h);
            f.kick(delta_px, now_s);
            f.tick(now_s) // 立即写回显示值（含橡皮筋压缩）
        };
        // 镜像树打补丁（渲染端表现层状态，Go 树未变即不被 Host 帧覆盖）。
        if let Some(scene_mut) = self.scene.as_mut() {
            find_by_nid_mut(scene_mut, container_nid, &mut |n: &mut SceneNode| {
                n.props.insert("scroll-top".into(), format!("{display}"));
            });
        }
        self.frame_dirty = true;
        self.request_redraw();
        let _ = box_y; // box_y 仅参与内容底边计算；绘制端按 clip 平移。
        true
    }

    /// 每帧推进所有滚动惯性状态，把新的显示值写回对应容器的 scroll-top。
    /// 返回本帧是否有滚动位置发生可见变化（供调用方置 frame_dirty）。
    pub fn tick_scroll(&mut self) -> bool {
        if self.scroll_flings.is_empty() {
            return false;
        }
        let now_s = self.anim_origin.elapsed().as_secs_f64();
        // 先采样出 (nid, display)，再释放 HashMap 借用后写回场景树。
        let mut updates: Vec<(u64, f32)> = Vec::new();
        for (&nid, f) in self.scroll_flings.iter_mut() {
            if !f.is_active() {
                continue;
            }
            updates.push((nid, f.tick(now_s)));
        }
        if updates.is_empty() {
            // 清理已静止的条目，避免长期驻留。
            self.scroll_flings.retain(|_, f| f.is_active());
            return false;
        }
        if let Some(scene_mut) = self.scene.as_mut() {
            use crate::scene::SceneNode;
            for (nid, display) in &updates {
                find_by_nid_mut(scene_mut, *nid, &mut |n: &mut SceneNode| {
                    n.props.insert("scroll-top".into(), format!("{display}"));
                });
            }
        }
        // 关键：滚动偏移是烘焙进 DisplayList 的（paint.rs emit 的 child_oy = y -
        // scroll_top），prepare 的 need_rebuild 不含滚动位置变化。滚轮当下由
        // scroll_container_at 置 frame_dirty 只重建第一帧；惯性/回弹的后续帧若
        // 不置脏，need_rebuild=false 会沿用旧 DisplayList → 画面冻结，表现为
        // "滚一下就不动了 / 滚动条消失"。播放时 Go 每帧发帧 apply_frame 置脏
        // 恰好掩盖，没播放时暴露。置脏后走 emit 纯滚动帧缓存路径（content_sig
        // 排除 scroll-top、命中后用 append_cmds_shifted 平移复用），成本可控。
        self.frame_dirty = true;
        self.scroll_flings.retain(|_, f| f.is_active());
        true
    }

    /// 是否仍有滚动惯性/回弹在进行（供 needs_continuous_redraw 判断）。
    pub fn has_active_fling(&self) -> bool {
        self.scroll_flings.values().any(|f| f.is_active())
    }

    /// 命中输入容器：返回 (容器 nid, 容器左缘 bx, 点击相对容器左缘的 x)。
    /// inputs 项是 (x,y,w,h,nid)，矩形含尾部空白——点击文字右侧空白处字级命中失败，
    /// 但容器命中成功，core 据此仍把光标定位到该 Input（几何列 clamp 到末尾）。
    pub fn hit_input_rect(&self, x: f32, y: f32) -> Option<(u64, f32, f32)> {
        self.display
            .inputs
            .iter()
            .filter(|(bx, by, bw, bh, _)| x >= *bx && x <= bx + bw && y >= *by && y <= by + bh)
            .min_by(|a, b| {
                (a.2 * a.3)
                    .partial_cmp(&(b.2 * b.3))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(bx, _, _, _, id)| (*id, *bx, x - *bx))
    }

    /// 点击是否落在输入框 → 生成 focus 事件
    pub fn hit_input(&self, x: f32, y: f32) -> Option<InputEvent> {
        self.hit_input_rect(x, y).map(|(id, _, _)| InputEvent {
            kind: "focus".into(),
            node_id: id.to_string(),
            event: String::new(),
            text: String::new(),
            x,
            y,
            mods: String::new(),
            ..Default::default()
        })
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        // 仅更新本端尺寸/缓存（P4.6：surface 重配置由渲染线程经 PresentHub 执行）。
        self.config.width = w.max(1);
        self.config.height = h.max(1);
        // dpr 可能随 size 事件变化（跨屏/系统缩放）：与 provider 重新同步。
        self.scale = self.provider.scale().max(0.01);
        self.logical = self.provider_logical();
        // 尺寸相关缓存失效：下一帧必须重算布局与文本。
        self.frame_dirty = true;
        self.cached_areas_dirty = true;
        self.glyph_cache.clear(); // 字号不变，但清空避免与旧尺寸残留帧误命中
    }

    /// 请求平台重绘一帧（转发 SurfaceProvider，内核不感知窗口机制）。
    pub fn request_redraw(&self) {
        self.provider.request_redraw();
    }

    /// 区域级穿透（MousePassthrough 区域模式）：从本帧 DisplayList 提取
    /// 「有内容」的矩形集合（窗口内容区物理像素，左上原点）。口径与旧
    /// skia glwindow 的 drawLogToInputRects 一致：只收真正画出来的不透明
    /// 内容（bg/渐变/图片/canvas/video/边框）+ 可交互命中框（无 bg 的
    /// 按钮/输入框也要可点）。空结果 = 整窗穿透。
    ///
    /// 带变更缓存：与上次应用结果相同返回 None（跳过 XShape 调用），
    /// 不同（或首帧/模式切换）返回 Some 并更新缓存。
    pub fn take_region_rects(&mut self, scale: f32) -> Option<Vec<crate::passthrough::InputRect>> {
        // 裁剪到窗口物理边界：滚动容器的内容盒可超出窗口底（命中框随内容移动），
        // 越界矩形无输入意义，反而让 XShape 集合无谓膨胀。
        let rects = region_rects(&self.display, scale, self.width, self.height);
        if self.last_region.as_deref() == Some(&rects[..]) {
            return None; // 与上次相同：无需重设 XShape
        }
        self.last_region = Some(rects.clone());
        Some(rects)
    }

    /// 模式切换（关闭→区域）后强制下一次 take_region_rects 必发。
    pub fn invalidate_region(&mut self) {
        self.last_region = None;
    }

    /// 移交 surface 与 present 模式集合（P4.6 present 线程化）：resumed 创建
    /// 渲染器后由宿主调用，surface 从此由专用渲染线程独占（acquire/present
    /// 不再占用事件循环线程）。config 克隆给渲染线程，本端保留尺寸字段供
    /// viewport/布局使用。
    pub fn take_surface_parts(
        &mut self,
    ) -> (wgpu::Surface<'static>, SurfaceConfiguration, Vec<PresentMode>) {
        let surface = self.surface.take().expect("surface taken twice");
        (surface, self.config.clone(), std::mem::take(&mut self.present_modes))
    }

    /// 同步渲染并 present（Android 直通路径专用：surface 不移交 PresentHub，
    /// 帧调度由宿主 paintClock 驱动，调用线程直接 acquire/encode/present）。
    /// 与桌面渲染线程每帧逻辑同源（prepare → acquire → draw → text → present）。
    /// 返回 false 表示本帧无可绘内容或 surface 出错（已自愈重配置，宿主可跳过）。
    pub fn render_now(&mut self) -> bool {
        let Some((frame, text)) = self.prepare() else {
            return false;
        };
        let tex = {
            let Some(surface) = self.surface.as_ref() else {
                return false;
            };
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(tex) => tex,
                wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
                other => {
                    // Outdated/Lost 自愈：按当前配置重建 surface，跳过本帧。
                    eprintln!("[rust-backend] android get_current_texture: {other:?}");
                    surface.configure(&self.device, &self.config);
                    return false;
                }
            }
        };
        let view = tex.texture.create_view(&Default::default());
        // screen uniform 必须在 begin_render_pass 之前逐层预写（pass 内写当前 pass 读不到）。
        self.prepare_layers(&frame, &text);
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: (frame.clear[0] / 255.0) as f64,
                            g: (frame.clear[1] / 255.0) as f64,
                            b: (frame.clear[2] / 255.0) as f64,
                            a: (frame.clear[3] / 255.0) as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // 分层绘制：每层 quad→text 交替，上层面板天然遮挡下层文字。
            if let Err(e) = self.draw_frame(&mut pass, &frame, &text) {
                eprintln!("[rust-backend] draw_frame: {e}");
            }
        }
        self.queue.submit(Some(enc.finish()));
        self.queue.present(tex); // wgpu 30：显式 present，Drop 只会 discard
        true
    }

    /// 无窗口离屏渲染（GPU Offscreen，P0 基础设施）：复用**本 Renderer 自身**的
    /// device/queue/gpu/atlas/viewport/text_renderer，在同一个 render pass 里画完
    /// GpuFrame 形状 + glyphon 文本，再 copy_texture_to_buffer 回读 RGBA8888。
    ///
    /// 关键约束：glyphon 的字形 atlas 纹理属于 self.device，必须与形状绘制共用
    /// 同一 device 的 render pass——绝不能另建独立 gx_gpu::Offscreen（跨 device
    /// 的 atlas 文本不会出现在结果里，这正是 gox-idea GPU 离屏丢字的根因）。
    /// 与 render_now 的绘制逻辑逐行同源，唯一差别是目标是自建离屏 texture 而非
    /// surface，且末尾多做一次像素回读。
    ///
    /// 先调 prepare() 得到 (GpuFrame, FrameText)，再调本方法。返回 RGBA8888
    /// （BGRA surface 已转 RGB），尺寸 = frame.w×frame.h。
    pub fn render_offscreen_rgba(
        &mut self,
        frame: &gx_gpu::GpuFrame,
        text: &FrameText,
    ) -> Result<Vec<u8>, String> {
        let w = frame.w.max(1);
        let h = frame.h.max(1);
        // 离屏 texture 必须与本 Renderer 的 atlas/glyph 管线同格式（atlas 在
        // new() 时按 config.format 创建），否则文字通道错位。复用 config.format。
        let format = self.config.format;
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gx-offscreen-target"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        // screen uniform 必须在 begin_render_pass 之前逐层预写（pass 内写当前 pass 读不到）。
        self.prepare_layers(frame, text);
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gx-offscreen"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: (frame.clear[0] / 255.0) as f64,
                            g: (frame.clear[1] / 255.0) as f64,
                            b: (frame.clear[2] / 255.0) as f64,
                            a: (frame.clear[3] / 255.0) as f64,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // 与 render_now 完全同源：分层 quad→text 交替绘制，上层天然遮挡下层文字。
            if let Err(e) = self.draw_frame(&mut pass, frame, text) {
                eprintln!("[rust-backend] offscreen draw_frame: {e}");
            }
        }
        self.queue.submit(Some(enc.finish()));

        // copy_texture_to_buffer + map_async 回读（bytes_per_row 按 256 对齐）。
        let bytes_per_row = w * 4;
        let padded = (bytes_per_row + 255) / 256 * 256;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gx-offscreen-readback"),
            size: (padded * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit(Some(enc.finish()));
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let mapped = slice.get_mapped_range().expect("buffer map");
        let mut out = Vec::with_capacity(bytes_per_row as usize * h as usize);
        for y in 0..h as usize {
            let row = &mapped[y * padded as usize..y * padded as usize + bytes_per_row as usize];
            // BGRA 目标才做 BGR→RGB 交换；RGBA 目标直接拷贝，统一输出 RGBA8888。
            let bgra = matches!(
                format,
                TextureFormat::Bgra8Unorm | TextureFormat::Bgra8UnormSrgb
            );
            for px in row.chunks_exact(4) {
                if bgra {
                    out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                } else {
                    out.extend_from_slice(&[px[0], px[1], px[2], px[3]]);
                }
            }
        }
        drop(mapped);
        buf.unmap();
        Ok(out)
    }
}

// ---------- 纯 CPU 基准（供 Go benchmark 通过 C ABI 驱动） ----------

/// 纯 CPU 管线基准：重复 iters 次「GRX1 解析 → 建镜像树 → Taffy 布局 → 生成绘制指令」。
/// 不创建 wgpu device / surface / 字体系统，不含任何 GPU 或窗口工作，返回耗时纳秒。
/// 用于与 Go/Skia 后端的 CPU 管线做公平对比。
pub fn bench_frame(buf: &[u8], width: f32, height: f32, iters: u32) -> Option<u64> {
    use crate::binprotocol::FrameView;
    use crate::scene::SceneNode;
    // 先解析一次建基线树（与真实后端首帧一致）。
    let view = FrameView::parse(buf)?;
    let root = SceneNode::from_frame(&view)?;
    let start = std::time::Instant::now();
    let mut sink = 0usize;
    for _ in 0..iters {
        // 每次克隆镜像树模拟"增量打补丁后的树"，再布局。克隆纳入计时以对齐真实帧成本。
        let tree = root.clone();
        let mut cache = crate::layout::LayoutCache::new();
        let dl = DisplayList::from_scene(&tree, width, height, &mut cache);
        sink = sink.wrapping_add(dl.shapes.len() + dl.texts.len());
    }
    let ns = start.elapsed().as_nanos() as u64;
    // 防止编译器优化掉结果。
    std::hint::black_box(sink);
    Some(ns)
}

// ---------- GPU 能力诊断（Android 真机排查 V2 初始化失败用） ----------

/// gpu_probe 主动枚举 wgpu 后端/适配器/设备，把每一步结果拼成可读字符串。
/// 与 Renderer::new 解耦：即使初始化 panic，本函数仍能在 Go 侧"诊断按钮"里
/// 被调用，返回为何走 GLES 回退的确切原因。全程 catch_unwind，绝不 panic 穿 FFI。
pub fn gpu_probe() -> String {
    fn step(out: &mut String, label: &str, f: impl FnOnce() -> String) {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(s) => out.push_str(&format!("[OK] {}: {}\n", label, s)),
            Err(_) => out.push_str(&format!("[PANIC] {}\n", label)),
        }
    }
    let mut out = String::new();
    out.push_str("=== wgpu GPU probe ===\n");
    out.push_str(&format!("backends compiled: {:?}\n", wgpu::Backends::all()));

    // 1) 建 instance
    let instance = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Instance::new(InstanceDescriptor::new_without_display_handle())
    })) {
        Ok(i) => i,
        Err(_) => {
            out.push_str("[PANIC] Instance::new\n");
            return out;
        }
    };
    out.push_str("[OK] Instance::new\n");

    // 2) 枚举所有 adapter（关键：看 Vulkan/GLES 各有没有设备）
    step(&mut out, "enumerate_adapters", || {
        let list = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::all()));
        if list.is_empty() {
            return "0 个适配器（wgpu 在本机拿不到任何 GPU 设备）".to_string();
        }
        let mut s = format!("{} 个:\n", list.len());
        for (i, a) in list.iter().enumerate() {
            let info = a.get_info();
            s.push_str(&format!(
                "  #{} name={} backend={:?} device={:?}\n",
                i, info.name, info.backend, info.device_type
            ));
        }
        s
    });

    // 3) 默认 request_adapter（Renderer::new 走的就是这条）
    let adapter = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pollster::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    })) {
        Ok(Ok(a)) => {
            let info = a.get_info();
            out.push_str(&format!(
                "[OK] request_adapter(default): {} {:?}\n",
                info.name, info.backend
            ));
            Some(a)
        }
        Ok(Err(e)) => {
            out.push_str(&format!("[FAIL] request_adapter(default): {} —— 这就是 Renderer::new 里 expect 崩溃、回退 GLES 的直接原因\n", e));
            None
        }
        Err(_) => {
            out.push_str("[PANIC] request_adapter(default)\n");
            None
        }
    };

    // 4) 尝试 request_device（adapter 有但 device 也可能失败）
    if let Some(a) = adapter {
        step(&mut out, "request_device", || {
            match pollster::block_on(a.request_device(&DeviceDescriptor::default())) {
                Ok(_) => "成功拿到 device+queue".to_string(),
                Err(e) => format!("失败: {}", e),
            }
        });
    }

    // 5) 低能耗/软件回退适配器再试一次（force_fallback_adapter）
    step(&mut out, "request_adapter(force_fallback)", || {
        match pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })) {
            Ok(a) => {
                let info = a.get_info();
                format!("拿到 {} {:?}", info.name, info.backend)
            }
            Err(e) => format!("没有 fallback 适配器: {}", e),
        }
    });

    out.push_str("=== end probe ===\n");
    out
}

/// 缓存命中路径基准：同一棵树重复 from_scene，验证布局复用（签名命中 →
/// 跳过 build+compute_layout，只跑 emit）的实际收益。与 bench_frame 的
/// 比值即「绘制属性变化帧相对全量帧的加速比」。
pub fn bench_frame_cached(buf: &[u8], width: f32, height: f32, iters: u32) -> Option<u64> {
    use crate::binprotocol::FrameView;
    use crate::scene::SceneNode;
    let view = FrameView::parse(buf)?;
    let root = SceneNode::from_frame(&view)?;
    let start = std::time::Instant::now();
    let mut sink = 0usize;
    let mut cache = crate::layout::LayoutCache::new();
    for _ in 0..iters {
        // 同一棵树（克隆模拟宿主每帧重建 styled 树，签名不变）→ 布局复用。
        let tree = root.clone();
        let dl = DisplayList::from_scene(&tree, width, height, &mut cache);
        sink = sink.wrapping_add(dl.shapes.len() + dl.texts.len());
    }
    assert!(cache.reuses > 0, "基准必须走到复用路径");
    let ns = start.elapsed().as_nanos() as u64;
    std::hint::black_box(sink);
    Some(ns)
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use crate::binprotocol::NodeType;
    use crate::scene::SceneNode;

    /// 回归：glyphon 0.9 的 TextBounds 必须是绝对屏幕坐标。overflow 容器内的
    /// 文本（clip 非全屏、x/y 较大）其 bounds 必须实际覆盖 glyph 的绝对坐标，
    /// 否则 prepare 阶段 `x > bounds_max` 会把字形全部剔除（GPU 离屏丢字根因）。
    #[test]
    fn text_bounds_are_absolute_and_cover_clipped_text() {
        // 编辑器代码：clip=(312,103,1082,22)，文本在 x=362,y=103（绝对坐标）。
        let b = Renderer::compute_text_bounds(Some((312.0, 103.0, 1082.0, 22.0)), 1400, 860, 1.0);
        assert_eq!(b.left, 292);
        assert_eq!(b.top, 83);
        assert_eq!(b.right, 1414);
        assert_eq!(b.bottom, 145);
        // glyph 绝对坐标必须落在 bounds 内——这是旧相对坐标实现失败的关键断言。
        let glyph_x = 362_i32;
        let glyph_y = 103_i32;
        assert!(glyph_x > b.left && glyph_x < b.right, "glyph x 必须在 bounds 内");
        assert!(glyph_y > b.top && glyph_y < b.bottom, "glyph y 必须在 bounds 内");

        // 窄列文件名：clip=(46,150,248,27)，文本 x=108,y=155。
        let b2 = Renderer::compute_text_bounds(Some((46.0, 150.0, 248.0, 27.0)), 1400, 860, 1.0);
        assert!(108_i32 > b2.left && 108_i32 < b2.right);
        assert!(155_i32 > b2.top && 155_i32 < b2.bottom, "文件名 y 必须在 bounds 内");

        // 无 clip：bounds 覆盖整个视口（+pad），不是旧实现硬编码的 720 宽。
        let b3 = Renderer::compute_text_bounds(None, 1400, 860, 1.0);
        assert_eq!(b3.right, 1420);
        assert_eq!(b3.bottom, 880);
        assert!(1390_i32 < b3.right, "宽屏右侧文本不得被 720 硬编码裁掉");

        // hiDPI：scale=2 时全部按物理像素放大（含 20*scale=40 的 pad）。
        let b4 = Renderer::compute_text_bounds(None, 700, 430, 2.0);
        assert_eq!(b4.right, 700 * 2 + 40);
        assert_eq!(b4.bottom, 430 * 2 + 40);
    }

    fn div(id: &str, props: &[(&str, &str)], children: Vec<SceneNode>) -> SceneNode {
        SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: id.into(),
            text: String::new(),
            nid: 1008,
            props: props
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            events: vec![],
            children,
        }
    }

    fn text(id: &str, text: &str, props: &[(&str, &str)]) -> SceneNode {
        SceneNode {
            typ: NodeType::Text,
            kind: "#text".into(),
            id: id.into(),
            text: text.into(),
            nid: 1009,
            props: props
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            events: vec![],
            children: vec![],
        }
    }

    // ---- Taffy 布局映射 ----

    #[test]
    fn hitboxes_expose_cursor_and_skip_pointer_events() {
        let mut btn = div(
            "btn",
            &[("width", "50"), ("height", "20"), ("cursor", "pointer")],
            vec![],
        );
        btn.events = vec!["on-click".into()];
        let mut pe = div(
            "pe",
            &[
                ("width", "50"),
                ("height", "20"),
                ("pointer-events", "none"),
            ],
            vec![],
        );
        pe.events = vec!["on-click".into()];
        let root = div(
            "root",
            &[
                ("width", "200"),
                ("height", "60"),
                ("flex-direction", "row"),
            ],
            vec![btn, pe],
        );
        let dl =
            DisplayList::from_scene(&root, 400.0, 200.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.hitboxes.len(), 1, "pointer-events:none 不登记命中框");
        let hb = &dl.hitboxes[0];
        assert_eq!(hb.4, 1008, "btn 节点 nid（测试 helper 顺序分配）");
        assert_eq!(hb.8, "pointer", "cursor 随命中框透出");
    }

    #[test]
    fn text_align_and_whitespace_and_weight_in_text_draws() {
        let root = div(
            "root",
            &[
                ("width", "100"),
                ("text-align", "center"),
                ("white-space", "normal"),
                ("font-weight", "700"),
            ],
            vec![text("t", "a   b", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 100.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.texts.len(), 1);
        let t = &dl.texts[0];
        assert_eq!(t.text, "a b", "white-space:normal 折叠空白");
        assert_eq!(t.weight, Some(700), "font-weight 进入 TextDraw");
        // text-align 定位用真实 advance（与绘制字形同源）。
        let tw = crate::wrap::text_width_real(&t.text, t.size);
        let want_dx = (100.0 - tw) / 2.0;
        assert!(
            (t.x - want_dx).abs() < 0.5,
            "center 落笔 x = {}, want ≈{}",
            t.x,
            want_dx
        );
    }

    #[test]
    fn auto_wrap_cjk_splits_into_multiple_lines() {
        // 父容器宽 100，CJK 每字 16px → 每行 6 字。20 字应折成多行，
        // TextDraw.text 含 \n，multiline=true。
        let root = div(
            "root",
            &[("width", "100")],
            vec![text("t", "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 300.0, 300.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert!(t.text.contains('\n'), "长 CJK 文本应折行，实际 {:?}", t.text);
        assert!(t.multiline, "折行后 multiline 应为 true");
        let lines = t.text.split('\n').count();
        assert!(lines >= 3, "20 个 CJK 字宽 320px / 100px 应至少 3 行，实际 {lines}");
        assert_eq!(t.text.replace('\n', "").chars().count(), 20, "折行不得丢字");
    }

    #[test]
    fn explicit_newline_splits_and_sets_multiline() {
        // 显式 \n 需 white-space:pre 才保留为硬换行（对齐 CSS/Web 默认折叠语义；
        // 未声明时 normal 会把换行折成空格，见 golden 场景 explicit-newline-raw）。
        let root = div(
            "root",
            &[("width", "500")],
            vec![text("t", "第一行\n第二行", &[("white-space", "pre")])],
        );
        let dl =
            DisplayList::from_scene(&root, 600.0, 300.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert_eq!(t.text, "第一行\n第二行", "显式 \\n 应保留为硬换行");
        assert!(t.multiline, "显式换行 multiline=true");
    }

    #[test]
    fn pre_line_keeps_newlines_but_folds_spaces() {
        let root = div(
            "root",
            &[("width", "500"), ("white-space", "pre-line")],
            vec![text("t", "  a \t b \n  c   ", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 600.0, 300.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert_eq!(t.text, "a b\nc", "pre-line 应折叠行内空白但保留 \\n，实际 {:?}", t.text);
        assert!(t.multiline);
    }

    #[test]
    fn nowrap_disables_auto_wrap() {
        let root = div(
            "root",
            &[("width", "100"), ("white-space", "nowrap")],
            vec![text("t", "一二三四五六七八九十", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 300.0, 300.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert!(!t.text.contains('\n'), "nowrap 不应自动折行，实际 {:?}", t.text);
        assert!(!t.multiline, "nowrap multiline=false");
    }

    #[test]
    fn multiline_center_uses_glyphon_align_not_dx() {
        let root = div(
            "root",
            &[("width", "100"), ("text-align", "center")],
            vec![text("t", "一二三四五六七八九十甲乙丙丁", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 300.0, 300.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert!(t.multiline, "应先折成多行");
        assert_eq!(t.align, 1, "center 对齐值应进入 TextDraw 供 glyphon 逐行对齐");
        assert!((t.x).abs() < 0.5, "多行时 x 平移应为 0（对齐交给 set_align）");
    }

    #[test]
    fn line_height_overrides_text_draw() {
        let root = div(
            "root",
            &[("width", "100"), ("line-height", "2")],
            vec![text("t", "hi", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 100.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert!(
            (t.line_height - 32.0).abs() < 0.1,
            "line-height:2 × 16px = 32, got {}",
            t.line_height
        );
    }

    #[test]
    fn line_height_inherits_from_parent() {
        // text 子节点自身无 line-height，应继承父容器的 1.5。
        let root = div(
            "root",
            &[("width", "100"), ("line-height", "1.5")],
            vec![div("wrap", &[], vec![text("t", "hi", &[])])],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 100.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert!(
            (t.line_height - 24.0).abs() < 0.1,
            "继承 1.5×16=24, got {}",
            t.line_height
        );
    }

    #[test]
    fn z_index_reorders_paint_order() {
        let mk = |id: &str, bg: &str, z: Option<&str>| {
            let mut props = vec![("width", "30"), ("height", "10"), ("bg", bg)];
            let mut p: Vec<(&str, &str)> = props.drain(..).collect();
            if let Some(zv) = z {
                p.push(("z-index", zv));
            }
            div(id, &p, vec![])
        };
        let root = div(
            "root",
            &[("width", "60"), ("height", "60")],
            vec![
                mk("a", "#010101", Some("5")),
                mk("b", "#020202", None),
                mk("c", "#030303", Some("-1")),
            ],
        );
        let dl =
            DisplayList::from_scene(&root, 100.0, 100.0, &mut crate::layout::LayoutCache::new());
        // 绘制顺序：c(-1) → b(0) → a(5)，同值保持文档序。
        let bgs: Vec<(u8, u8, u8)> = dl
            .shapes
            .iter()
            .filter(|s| s.bg_present)
            .map(|s| s.bg)
            .collect();
        assert_eq!(
            bgs,
            vec![(0x03, 0x03, 0x03), (0x02, 0x02, 0x02), (0x01, 0x01, 0x01)],
            "z-index 应重排绘制顺序: {:?}",
            bgs
        );
    }

    #[test]
    fn text_sig_includes_weight() {
        let mut t = TextDraw {
            id: 7,
            text: "hi".into(),
            x: 0.0,
            y: 0.0,
            size: 16.0,
            color: (0, 0, 0),
            clip: None,
            spans: vec![],
            selection: None,
            family: None,
            weight: None,
            line_height: 0.0,
            alpha: 1.0,
            align: 0,
            multiline: false,
            strikethrough: false,
            underline: false,
            letter_spacing: 0.0,
        };
        assert!(!text_sig(&t).contains("@w"));
        t.weight = Some(700);
        assert!(text_sig(&t).contains("@w700"), "字重变化应触发重新 shape");
    }
    /// flex:1 简写（React Native Yoga 标准写法，RNW 官方 Calculator 使用）：
    /// 4 个按钮在 400px 行里应各 100px。修复前 Taffy 默认 flex_basis=auto，
    /// 按内容宽度打底 → 命中框窄成内容宽（界面挤成一团）。
    /// 本用例复现并防回归；修复点是 paint.rs 把 flex 简写展开为 grow/shrink/basis:0。
    #[test]
    fn flex_shorthand_rnw_calculator() {
        let mut buttons = Vec::new();
        for i in 0..4 {
            let mut b = div(&format!("btn{}", i), &[("flex", "1")], vec![]);
            b.events = vec!["on-click".into()];
            buttons.push(b);
        }
        let root = div(
            "root",
            &[("width", "400"), ("height", "120"), ("flex-direction", "row")],
            buttons,
        );
        let dl =
            DisplayList::from_scene(&root, 400.0, 120.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.hitboxes.len(), 4, "4 个按钮都应登记命中框");
        let widths: Vec<f32> = dl.hitboxes.iter().map(|h| h.2).collect();
        for (i, w) in widths.iter().enumerate() {
            assert!(
                (*w - 100.0).abs() < 1.0,
                "RN flex:1 按钮[{}] 宽度={:.1}, want 100（4 等分 400px）; widths={:?}",
                i,
                w,
                widths
            );
        }
    }

    /// 百分比尺寸（RN 井字棋格子 width:"33.3%" + flex-wrap，300px 棋盘每行 3 格各 100px）。
    /// 修复前 parse_px 不认 "%"，width 未设置 → 命中框宽度退化成 0（界面挤成一团）。
    #[test]
    fn percent_size_tic_tac_toe() {
        let mut cells = Vec::new();
        for i in 0..9 {
            let mut c = div(
                &format!("cell{}", i),
                &[("width", "33.3%"), ("height", "33.3%")],
                vec![],
            );
            c.events = vec!["on-click".into()];
            cells.push(c);
        }
        let root = div(
            "board",
            &[
                ("width", "300"),
                ("height", "300"),
                ("flex-direction", "row"),
                ("flex-wrap", "wrap"),
            ],
            cells,
        );
        let dl =
            DisplayList::from_scene(&root, 300.0, 300.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.hitboxes.len(), 9, "9 个格子都应登记命中框");
        let widths: Vec<f32> = dl.hitboxes.iter().map(|h| h.2).collect();
        for (i, w) in widths.iter().enumerate() {
            assert!(
                (*w - 100.0).abs() < 1.5,
                "格子[{}] 宽度={:.1}, want 100（300px 每行 3 格 33.3%）; widths={:?}",
                i,
                w,
                widths
            );
        }
    }

    /// text-decoration:line-through（RN Todo 完成项 textDecorationLine）：
    /// 父容器声明 → 文本子节点继承 strikethrough；emit 应额外产出一条细矩形删除线。
    #[test]
    fn text_decoration_line_through() {
        let root = div(
            "row",
            &[("text-decoration", "line-through"), ("width", "200"), ("height", "40")],
            vec![text("t1", "done task", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 40.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.texts.len(), 1, "应有 1 条文本");
        assert!(dl.texts[0].strikethrough, "文本应继承 strikethrough=true");
        // 删除线作为细矩形 ShapeDraw：高度 ≤ fontSize*0.1 且宽度 > 0。
        let strikes: Vec<_> = dl.shapes.iter().filter(|s| s.h > 0.0 && s.h <= 2.0 && s.w > 0.0).collect();
        assert!(!strikes.is_empty(), "应产出至少一条删除线矩形, shapes={:?}", dl.shapes.iter().map(|s| (s.x, s.y, s.w, s.h)).collect::<Vec<_>>());
    }

    /// text-decoration:underline（IME 组字 preedit span）：父容器声明 → 文本子节点
    /// 继承 underline；emit 应额外产出一条细矩形下划线，且位置在基线之下（与删除线区分）。
    #[test]
    fn text_decoration_underline() {
        let root = div(
            "row",
            &[("text-decoration", "underline"), ("width", "200"), ("height", "40")],
            vec![text("t1", "nihao", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 40.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.texts.len(), 1, "应有 1 条文本");
        assert!(dl.texts[0].underline, "文本应继承 underline=true");
        assert!(!dl.texts[0].strikethrough, "underline 不应误置 strikethrough");
        // 下划线是细矩形；其 y 应大于文本行盒 y + size（基线下方）。
        let t = &dl.texts[0];
        let baseline = t.y + t.size;
        let unders: Vec<_> = dl
            .shapes
            .iter()
            .filter(|s| s.h > 0.0 && s.h <= 2.0 && s.w > 0.0 && s.y >= baseline - 1.0)
            .collect();
        assert!(!unders.is_empty(), "应产出至少一条下划线矩形, shapes={:?}", dl.shapes.iter().map(|s| (s.x, s.y, s.w, s.h)).collect::<Vec<_>>());
    }

    /// underline 与 line-through 可共存（如 "underline line-through"），两种装饰都绘制。
    #[test]
    fn text_decoration_underline_and_line_through() {
        let root = div(
            "row",
            &[("text-decoration-line", "underline line-through"), ("width", "200"), ("height", "40")],
            vec![text("t1", "ab", &[])],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 40.0, &mut crate::layout::LayoutCache::new());
        let t = &dl.texts[0];
        assert!(t.underline && t.strikethrough, "两种装饰都应解析");
        let thin: Vec<_> = dl.shapes.iter().filter(|s| s.h > 0.0 && s.h <= 2.0 && s.w > 0.0).collect();
        assert!(thin.len() >= 2, "应产出至少 2 条装饰矩形(下划线+删除线), got {}", thin.len());
    }

    #[test]
    fn border_radius_percent() {
        // CSS border-radius:50% 画圆形头像：100×100 盒子的圆角半径应为 50。
        // parse_px 不认 %，修复前 radius=0（直角方块）。
        let root = div(
            "avatar",
            &[("width", "100"), ("height", "100"), ("bg", "#ff0000"), ("border-radius", "50%")],
            vec![],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 200.0, &mut crate::layout::LayoutCache::new());
        let bg = dl.shapes.iter().find(|s| s.w > 0.0 && s.h > 0.0 && (s.radius - 50.0).abs() < 1.5);
        assert!(
            bg.is_some(),
            "border-radius:50%% 的 100×100 盒子应画 r≈50 圆角, shapes={:?}",
            dl.shapes.iter().map(|s| (s.x, s.y, s.w, s.h, s.radius)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn border_corner_radii_parse() {
        // 四角独立圆角：逐角 prop 解析进 ShapeDraw.corners [TL,TR,BR,BL]；
        // 未声明的角沿用统一 border-radius 作为默认。
        let root = div(
            "card",
            &[
                ("width", "100"), ("height", "100"),
                ("border-radius", "4"),
                ("border-top-left-radius", "8"),
                ("border-bottom-right-radius", "12px"),
            ],
            vec![],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 200.0, &mut crate::layout::LayoutCache::new());
        let with_corners: Vec<_> = dl.shapes.iter().filter_map(|s| s.corners).collect();
        assert!(!with_corners.is_empty(), "应有逐角圆角 ShapeDraw");
        let c = with_corners[0];
        // 索引 0..3 = TL/TR/BR/BL；TR/BL 未声明，沿用统一 radius=4。
        assert!((c[0] - 8.0).abs() < 0.01, "TL 应为 8, got {}", c[0]);
        assert!((c[1] - 4.0).abs() < 0.01, "TR 应沿用统一 4, got {}", c[1]);
        assert!((c[2] - 12.0).abs() < 0.01, "BR 应为 12px, got {}", c[2]);
        assert!((c[3] - 4.0).abs() < 0.01, "BL 应沿用统一 4, got {}", c[3]);
    }

    #[test]
    fn corner_style_continuous_parse() {
        // corner-style=continuous 解析进 ShapeDraw.continuous；缺省为 false（零回归）。
        let root = div(
            "card",
            &[
                ("width", "100"), ("height", "100"),
                ("border-radius", "12"), ("corner-style", "continuous"),
            ],
            vec![],
        );
        let dl =
            DisplayList::from_scene(&root, 200.0, 200.0, &mut crate::layout::LayoutCache::new());
        let cont = dl.shapes.iter().filter(|s| s.w > 0.0 && s.h > 0.0).find(|s| s.continuous);
        assert!(cont.is_some(), "corner-style=continuous 应产生 continuous ShapeDraw");

        let plain = div(
            "card",
            &[("width", "100"), ("height", "100"), ("border-radius", "12")],
            vec![],
        );
        let dl =
            DisplayList::from_scene(&plain, 200.0, 200.0, &mut crate::layout::LayoutCache::new());
        assert!(
            dl.shapes.iter().filter(|s| s.w > 0.0 && s.h > 0.0).all(|s| !s.continuous),
            "未声明 corner-style 时 continuous 应为 false（零回归）"
        );
    }

    #[test]
    fn border_corner_radii_absent() {
        // 无逐角声明：corners=None，绘制与统一 radius 完全一致（零回归）。
        let root = div(
            "plain",
            &[("width", "50"), ("height", "50"), ("border-radius", "6")],
            vec![],
        );
        let dl =
            DisplayList::from_scene(&root, 100.0, 100.0, &mut crate::layout::LayoutCache::new());
        assert!(
            dl.shapes.iter().all(|s| s.corners.is_none()),
            "无逐角声明时 corners 应为 None"
        );
    }

    #[test]
    fn edge_border_bottom() {
        // RN 列表分隔线：borderBottomWidth:0.5 + borderColor:#ccc → 只有底边。
        // 修复前 GX 忽略单边边框，edges=None（无分隔线）。
        let root = div(
            "row",
            &[("width", "200"), ("height", "40"), ("border-bottom-width", "0.5"), ("border-color", "#cccccc")],
            vec![],
        );
        let dl =
            DisplayList::from_scene(&root, 300.0, 100.0, &mut crate::layout::LayoutCache::new());
        let with_edges: Vec<_> = dl.shapes.iter().filter_map(|s| s.edges.as_ref()).collect();
        assert!(!with_edges.is_empty(), "应有单边边框 ShapeDraw, shapes={:?}", dl.shapes.iter().map(|s| s.edges).collect::<Vec<_>>());
        let e = with_edges[0];
        assert!((e[2].1 - 0.5).abs() < 0.01, "bottom 边宽应为 0.5, got {}", e[2].1);
        assert!(e[0].1 == 0.0 && e[1].1 == 0.0 && e[3].1 == 0.0, "只应有底边, edges={:?}", e);
        assert_eq!(e[2].0, (204, 204, 204, 255), "底边色应为 #ccc, got {:?}", e[2].0);
    }

    #[test]
    fn edge_arc_sectors_only_with_radius() {
        // 有圆角（border-top-color + border-radius spinner）→ 走 arc 扇区圆弧；
        // 无圆角（RN 分隔线）→ None 走矩形细条，零回归。
        assert_eq!(Renderer::edge_arc_sectors(0.0), None, "无圆角应走矩形细条");
        assert_eq!(Renderer::edge_arc_sectors(1.0), None, "1px 及以下仍走矩形细条");
        let sectors = Renderer::edge_arc_sectors(20.0).expect("圆角应有扇区");
        assert_eq!(sectors[0], [-135.0, -45.0], "top 上半扇区");
        assert_eq!(sectors[2], [45.0, 135.0], "bottom 下半扇区");
        assert_eq!(sectors[3], [135.0, -135.0], "left 跨 ±180");
    }

    #[test]
    fn rn_shadow_props() {
        // RN 拆分阴影 shadowColor/Offset/Opacity/Radius（Shop-React-Native 卡片写法）→ 合成 BoxShadow。
        // 修复前 GX 只认 box-shadow，拆分属性被忽略，shadow=None（无阴影）。
        let root = div(
            "card",
            &[
                ("width", "100"), ("height", "40"), ("bg", "#ffffff"),
                ("shadow-color", "gray"), ("shadow-offset-x", "1.5"), ("shadow-offset-y", "1"),
                ("shadow-opacity", "0.5"), ("shadow-radius", "2"),
            ],
            vec![],
        );
        let dl =
            DisplayList::from_scene(&root, 300.0, 100.0, &mut crate::layout::LayoutCache::new());
        let sh = dl.shapes.iter().find_map(|s| s.shadow.as_ref());
        let sh = sh.expect("拆分阴影应合成 shadow, shapes={:?}");
        assert!((sh.offset_x - 1.5).abs() < 0.01, "offset_x 应为 1.5, got {}", sh.offset_x);
        assert!((sh.offset_y - 1.0).abs() < 0.01, "offset_y 应为 1, got {}", sh.offset_y);
        assert!((sh.blur - 2.0).abs() < 0.01, "blur 应等于 shadow-radius=2, got {}", sh.blur);
        // gray = (128,128,128)，opacity 0.5 → alpha≈128
        assert!(sh.color.3 >= 120 && sh.color.3 <= 135, "alpha 应≈128, got {}", sh.color.3);
        // 显式 box-shadow 优先，不被拆分覆盖
        let root2 = div("card", &[("box-shadow", "0 2px 4px 0 rgba(0,0,0,0.3)"), ("shadow-offset-x", "5")], vec![]);
        let dl2 = DisplayList::from_scene(&root2, 300.0, 100.0, &mut crate::layout::LayoutCache::new());
        let sh2 = dl2.shapes.iter().find_map(|s| s.shadow.as_ref()).unwrap();
        assert!(sh2.offset_x == 0.0, "显式 box-shadow 应优先, offset_x={}", sh2.offset_x);
    }
}

// ---------------------------------------------------------------------------
// 三端一致性矩阵测试（与 backend/skia/threeway_test.go、backend/web/threeway_test.go
// 共享同一份 testdata/threeway/cases.json）。任何一条失败都意味着 Rust 端该
// 样式属性未实现、Taffy 映射传值错误或与 Web/Skia 语义不一致。
// 运行：cargo test --manifest-path backend/rust/rust/Cargo.toml threeway_matrix
// ---------------------------------------------------------------------------
#[cfg(test)]
mod threeway_tests {
    use super::*;
    use crate::binprotocol::NodeType;
    use crate::scene::SceneNode;

    fn tw_build(v: &serde_json::Value, id_counter: &mut usize) -> SceneNode {
        let kind = v["kind"].as_str().unwrap_or("div");
        let mut props: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        if let Some(map) = v["props"].as_object() {
            for (k, pv) in map {
                props.insert(k.clone(), pv.as_str().unwrap_or_default().to_string());
            }
        }
        if let Some(name) = v["name"].as_str() {
            props.insert("gx-name".into(), name.into());
        }
        *id_counter += 1;
        let id = id_counter.to_string();
        let nid = *id_counter as u64;
        let mut children = vec![];
        if let Some(arr) = v["children"].as_array() {
            for c in arr {
                children.push(tw_build(c, id_counter));
            }
        }
        if kind == "text" {
            SceneNode {
                typ: NodeType::Text,
                kind: "#text".into(),
                id,
                nid,
                text: v["text"].as_str().unwrap_or("").into(),
                props,
                events: vec![],
                children,
            }
        } else {
            // Skia 端对全部 div 登记命中框；镜像对齐：每个 div 视作可命中。
            SceneNode {
                typ: NodeType::Div,
                kind: "div".into(),
                id,
                nid,
                text: String::new(),
                props,
                events: vec!["on-click".into()],
                children,
            }
        }
    }

    fn tw_hex(c: (u8, u8, u8)) -> String {
        format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
    }

    #[derive(Clone)]
    struct TwRect {
        bg: String,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rotate: f32,
        tx: f32,
        ty: f32,
        scale: f32,
        sx: f32,
        sy: f32,
    }
    #[derive(Clone)]
    struct TwText {
        text: String,
        x: f32,
        y: f32,
    }

    fn tw_observe(
        dl: &DisplayList,
        bg_by_id: &std::collections::HashMap<String, String>,
    ) -> (Vec<TwRect>, Vec<TwText>) {
        let mut rects = vec![];
        for s in &dl.shapes {
            if s.bg_present && s.bg_gradient.is_none() {
                rects.push(TwRect {
                    bg: tw_hex(s.bg),
                    x: s.x,
                    y: s.y,
                    w: s.w,
                    h: s.h,
                    rotate: s.rotate,
                    tx: s.translate_x,
                    ty: s.translate_y,
                    scale: s.scale,
                    sx: s.scale * s.scale_x,
                    sy: s.scale * s.scale_y,
                });
            }
        }
        let mut texts = vec![];
        for t in &dl.texts {
            texts.push(TwText {
                text: t.text.clone(),
                x: t.x,
                y: t.y,
            });
        }
        // 命中观测对齐 Skia HitTest：逆序（自顶向下）第一个包含点的命中框。
        let _ = bg_by_id;
        (rects, texts)
    }

    fn tw_hit_at(
        dl: &DisplayList,
        bg_by_id: &std::collections::HashMap<String, String>,
        px: f32,
        py: f32,
    ) -> (String, String) {
        for hb in dl.hitboxes.iter().rev() {
            let (x, y, w, h, id, _, _, clip, cursor) = hb;
            let contains = px >= *x && px < x + *w && py >= *y && py < y + *h;
            if contains && !clip_rejects(*clip, px, py, 0.0, 0.0) {
                return (
                    bg_by_id.get(&id.to_string()).cloned().unwrap_or_default(),
                    cursor.clone(),
                );
            }
        }
        (String::new(), String::new())
    }

    fn near(a: f32, b: f64, tol: f64) -> bool {
        ((a as f64 - b).abs()) <= tol
    }

    #[test]
    fn threeway_matrix() {
        let manifest = env!("CARGO_MANIFEST_DIR");
        let path = std::env::var("GX_THREEWAY_CASES")
            // gox-backend 仓根在 rust/rust 上两级（旧 gox 仓是 backend/rust/rust
            // 三级——拆仓去掉 backend/ 中间层后层级少一）。
            .unwrap_or_else(|_| format!("{}/../../testdata/threeway/cases.json", manifest));
        let raw =
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("读取用例 {}: {}", path, e));
        let suite: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let (vw, vh) = {
            let vp = suite["viewport"].as_array().unwrap();
            (
                vp[0].as_f64().unwrap() as f32,
                vp[1].as_f64().unwrap() as f32,
            )
        };

        let mut fails: Vec<String> = vec![];
        let mut case_reports: Vec<serde_json::Value> = vec![];
        for case in suite["cases"].as_array().unwrap() {
            let name = case["name"].as_str().unwrap_or("?").to_string();
            let mut counter = 0usize;
            let mut bg_by_id = std::collections::HashMap::new();
            let root = tw_build(&case["scene"], &mut counter);
            // 构造后收集 id → bg 便于命中目标识别。
            fn collect(n: &SceneNode, m: &mut std::collections::HashMap<String, String>) {
                if let Some(bg) = n.props.get("bg") {
                    m.insert(n.id.clone(), bg.clone());
                }
                for c in &n.children {
                    collect(c, m);
                }
            }
            collect(&root, &mut bg_by_id);
            let dl = DisplayList::from_scene(&root, vw, vh, &mut crate::layout::LayoutCache::new());
            let (rects, texts) = tw_observe(&dl, &bg_by_id);
            let mut case_fails: Vec<String> = vec![];
            let first_rect = |bg: &str| rects.iter().find(|r| r.bg == bg).cloned();
            let first_text = |s: &str| texts.iter().find(|t| t.text == s).cloned();

            for e in case["expect"].as_array().unwrap() {
                let kind = e["kind"].as_str().unwrap_or("");
                match kind {
                    "rect" | "text" | "text-dx" | "text-dy" | "order" | "hit" | "transform" => {}
                    _ => continue, // style/css 仅 Web 端评估
                }
                match kind {
                    "transform" => {
                        // 观测面记录 transform 三分量（真实像素变换由 GPU/CPU
                        // 后端作用于几何，headless 只断言 transform 被解析并填充到绘制指令）。
                        let bg = e["bg"].as_str().unwrap_or("");
                        match first_rect(bg) {
                            None => case_fails.push(format!(
                                "[rust] {}: transform {} 矩形未绘制",
                                name, bg
                            )),
                            Some(r) => {
                                let tol = e["tol"].as_f64().unwrap_or(1.0);
                                let rot = e["rotate"].as_f64().unwrap_or(0.0);
                                if !near(r.rotate, rot, tol) {
                                    case_fails.push(format!(
                                        "[rust] {}: transform {} rotate={:.1} want {}（transform 未被消费）",
                                        name, bg, r.rotate, rot
                                    ));
                                }
                                if let Some(want) = e["tx"].as_f64() {
                                    if !near(r.tx, want, tol) {
                                        case_fails.push(format!(
                                            "[rust] {}: transform {} tx={:.1} want {}", name, bg, r.tx, want
                                        ));
                                    }
                                }
                                if let Some(want) = e["ty"].as_f64() {
                                    if !near(r.ty, want, tol) {
                                        case_fails.push(format!(
                                            "[rust] {}: transform {} ty={:.1} want {}", name, bg, r.ty, want
                                        ));
                                    }
                                }
                                if let Some(want) = e["scale"].as_f64() {
                                    if !near(r.scale, want, 0.01) {
                                        case_fails.push(format!(
                                            "[rust] {}: transform {} scale={:.2} want {}", name, bg, r.scale, want
                                        ));
                                    }
                                }
                                if let Some(want) = e["sx"].as_f64() {
                                    if !near(r.sx, want, 0.01) {
                                        case_fails.push(format!(
                                            "[rust] {}: transform {} sx={:.2} want {}", name, bg, r.sx, want
                                        ));
                                    }
                                }
                                if let Some(want) = e["sy"].as_f64() {
                                    if !near(r.sy, want, 0.01) {
                                        case_fails.push(format!(
                                            "[rust] {}: transform {} sy={:.2} want {}", name, bg, r.sy, want
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    "rect" => {
                        let bg = e["bg"].as_str().unwrap_or("");
                        match first_rect(bg) {
                            None => case_fails.push(format!(
                                "[rust] {}: rect {} 未绘制（属性未消费或颜色未透传）",
                                name, bg
                            )),
                            Some(r) => {
                                for (got, want, label) in [
                                    (r.x, e["x"].as_f64().unwrap_or(0.0), "x"),
                                    (r.y, e["y"].as_f64().unwrap_or(0.0), "y"),
                                    (r.w, e["w"].as_f64().unwrap_or(0.0), "w"),
                                    (r.h, e["h"].as_f64().unwrap_or(0.0), "h"),
                                ] {
                                    let tol = e["tol"].as_f64().unwrap_or(1.0);
                                    if !near(got, want, tol) {
                                        case_fails.push(format!(
                                            "[rust] {}: rect {} {}={:.1} want {}",
                                            name, bg, label, got, want
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    "text" | "text-dx" | "text-dy" => {
                        let txt = e["text"].as_str().unwrap_or("");
                        match first_text(txt) {
                            None => case_fails.push(format!(
                                "[rust] {}: text {:?} 未绘制（文本属性未消费或内容被错误改写）",
                                name, txt
                            )),
                            Some(t) => {
                                match kind {
                                    "text-dx" => {
                                        let want = e["x"].as_f64().unwrap_or(0.0);
                                        let tol = e["tol"].as_f64().unwrap_or(1.0);
                                        if !near(t.x, want, tol) {
                                            case_fails.push(format!(
                                                "[rust] {}: text {:?} x={:.1} want {}(±{})",
                                                name, txt, t.x, want, tol
                                            ));
                                        }
                                    }
                                    "text-dy" => {
                                        let anc = e["anchor"].as_str().unwrap_or("");
                                        match first_text(anc) {
                                            None => case_fails.push(format!(
                                                "[rust] {}: anchor text {:?} 未绘制",
                                                name, anc
                                            )),
                                            Some(a) => {
                                                let want = e["dy"].as_f64().unwrap_or(0.0);
                                                let tol = e["tol"].as_f64().unwrap_or(1.0);
                                                if !near(t.y - a.y, want, tol) {
                                                    case_fails.push(format!("[rust] {}: text {:?} dy={:.1} want {}(±{})", name, txt, t.y - a.y, want, tol));
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    "order" => {
                        let bgs: Vec<&str> = e["bgs"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter_map(|v| v.as_str())
                            .collect();
                        let mut pos: Vec<usize> = vec![];
                        for bg in &bgs {
                            match rects.iter().position(|r| r.bg == *bg) {
                                Some(i) => pos.push(i),
                                None => {
                                    case_fails.push(format!(
                                        "[rust] {}: order {:?} 有 bg 未绘制",
                                        name, bgs
                                    ));
                                    pos.clear();
                                    break;
                                }
                            }
                        }
                        if !pos.is_empty() {
                            for w in pos.windows(2) {
                                if w[0] >= w[1] {
                                    case_fails.push(format!(
                                        "[rust] {}: order {:?} z-index 绘制顺序不符",
                                        name, bgs
                                    ));
                                    break;
                                }
                            }
                        }
                    }
                    "hit" => {
                        let px = e["x"].as_f64().unwrap_or(0.0) as f32;
                        let py = e["y"].as_f64().unwrap_or(0.0) as f32;
                        let (bg, cursor) = tw_hit_at(&dl, &bg_by_id, px, py);
                        let want_target = e["target"].as_str().unwrap_or("");
                        if want_target.is_empty() {
                            if !bg.is_empty() {
                                case_fails.push(format!(
                                    "[rust] {}: hit({},{}) 命中了 {}，期望空白区",
                                    name, px, py, bg
                                ));
                            }
                        } else if bg != want_target {
                            case_fails.push(format!("[rust] {}: hit({},{}) = {}, want {}（pointer-events 命中豁免或 z 序不符）", name, px, py, bg, want_target));
                        }
                        if let Some(wc) = e["cursor"].as_str() {
                            if !wc.is_empty() && cursor != wc {
                                case_fails.push(format!(
                                    "[rust] {}: hit({},{}) cursor = {}, want {}",
                                    name, px, py, cursor, wc
                                ));
                            }
                        }
                    }
                    _ => {}
                }
            }
            // 收集 per-case 结果（供报告落盘与总断言）。
            case_reports.push(serde_json::json!({
                "name": name,
                "pass": case_fails.is_empty(),
                "fails": case_fails,
            }));
            for f in &case_fails {
                fails.push(f.clone());
            }
        }

        // 报告落盘（供脚本汇总矩阵）。
        if let Ok(out) = std::env::var("GX_THREEWAY_OUT") {
            let report = serde_json::json!({"backend": "rust", "cases": case_reports});
            let _ = std::fs::write(
                &out,
                serde_json::to_string_pretty(&report).unwrap_or_default(),
            );
        }
        assert!(
            fails.is_empty(),
            "三端矩阵 Rust 端失败 {} 项:\n{}",
            fails.len(),
            fails.join("\n")
        );
    }
}

/// 递归收集树中所有容器当前写回的 scroll-top（按 nid）。
/// 用于全量帧重建镜像树时保留滚动位置这一「渲染端表现层状态」。
fn collect_scroll_top(
    node: &crate::scene::SceneNode,
    out: &mut Vec<(u64, String)>,
) {
    if let Some(top) = node.props.get("scroll-top") {
        // 只保留非零位置；为 0 的无需恢复（省去无谓写入）。
        if top.parse::<f32>().map(|v| v.abs() > 0.01).unwrap_or(false) {
            out.push((node.nid, top.clone()));
        }
    }
    for c in &node.children {
        collect_scroll_top(c, out);
    }
}

/// 按 nid 在镜像树找节点并执行补丁（滚动偏移写回用）。
fn find_by_nid_mut(
    root: &mut crate::scene::SceneNode,
    nid: u64,
    patch: &mut dyn FnMut(&mut crate::scene::SceneNode),
) -> bool {
    if root.nid == nid {
        patch(root);
        return true;
    }
    for c in &mut root.children {
        if find_by_nid_mut(c, nid, patch) {
            return true;
        }
    }
    false
}

/// 从 DisplayList 提取区域级穿透的输入形状（物理像素）。见 take_region_rects。
fn region_rects(
    dl: &DisplayList,
    scale: f32,
    phys_w: u32,
    phys_h: u32,
) -> Vec<crate::passthrough::InputRect> {
    let mut rects: Vec<crate::passthrough::InputRect> = Vec::new();
    let mut push = |x: f32, y: f32, w: f32, h: f32| {
        // 物理像素 + 窗口边界裁剪（与 [0,0,phys_w,phys_h] 求交）。
        let mut x0 = (x * scale).floor() as i32;
        let mut y0 = (y * scale).floor() as i32;
        let mut x1 = ((x + w) * scale).ceil() as i32;
        let mut y1 = ((y + h) * scale).ceil() as i32;
        x0 = x0.max(0);
        y0 = y0.max(0);
        x1 = x1.min(phys_w as i32);
        y1 = y1.min(phys_h as i32);
        if x1 - x0 <= 0 || y1 - y0 <= 0 {
            return;
        }
        rects.push(crate::passthrough::InputRect {
            x: x0,
            y: y0,
            w: x1 - x0,
            h: y1 - y0,
        });
    };
    for sh in &dl.shapes {
        // 真正画出来的内容：纯色底（bg_present）、渐变（shader 画底）、
        // 图片、canvas、video、边框；opacity==0 的节点整树不可见。
        let painted = sh.bg_present
            || sh.bg_gradient.is_some()
            || sh.img.is_some()
            || sh.bg_image.is_some()
            || sh.canvas.is_some()
            || sh.canvas_cmds.is_some()
            || sh.video.is_some()
            || sh.border.is_some();
        if painted && sh.alpha > 0.0 {
            push(sh.x, sh.y, sh.w, sh.h);
        }
    }
    // 可交互命中框：无 bg 的按钮/文字输入等也必须可点（与 Web 命中语义一致）。
    for hb in &dl.hitboxes {
        push(hb.0, hb.1, hb.2, hb.3);
    }
    rects
}

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn region_rects_filters_content_and_scale() {
        let mut dl = DisplayList::new();
        // 有 bg 的内容矩形（逻辑 10,20,30,40 → 物理 ×2）。
        dl.shapes.push(ShapeDraw {
            x: 10.0, y: 20.0, w: 30.0, h: 40.0,
            bg: (255, 0, 0),
            bg_present: true,
            bg_gradient: None,
            radius: 0.0,
            continuous: false,
            corners: None,
            border: None,
            edges: None,
            shadow: None,
            clip: ClipRect::default(),
            img: None,
            bg_image: None,
            canvas: None,
            canvas_cmds: None,
            canvas_id: String::new(),
            alpha: 1.0,
            video: None,
            video_id: String::new(),
            rotate: 0.0,
            translate_x: 0.0,
            translate_y: 0.0,
            scale: 1.0,
            scale_x: 1.0,
            scale_y: 1.0,
        });
        // 透明节点（无 bg 无图片）：不算内容。
        dl.shapes.push(ShapeDraw {
            x: 0.0, y: 0.0, w: 500.0, h: 500.0,
            bg: (0, 0, 0),
            bg_present: false,
            bg_gradient: None,
            radius: 0.0,
            continuous: false,
            corners: None,
            border: None,
            edges: None,
            shadow: None,
            clip: ClipRect::default(),
            img: None,
            bg_image: None,
            canvas: None,
            canvas_cmds: None,
            canvas_id: String::new(),
            alpha: 1.0,
            video: None,
            video_id: String::new(),
            rotate: 0.0,
            translate_x: 0.0,
            translate_y: 0.0,
            scale: 1.0,
            scale_x: 1.0,
            scale_y: 1.0,
        });
        // opacity=0 的内容：整树不可见，剔除。
        dl.shapes.push(ShapeDraw {
            x: 1.0, y: 1.0, w: 9.0, h: 9.0,
            bg: (0, 255, 0),
            bg_present: true,
            bg_gradient: None,
            radius: 0.0,
            continuous: false,
            corners: None,
            border: None,
            edges: None,
            shadow: None,
            clip: ClipRect::default(),
            img: None,
            bg_image: None,
            canvas: None,
            canvas_cmds: None,
            canvas_id: String::new(),
            alpha: 0.0,
            video: None,
            video_id: String::new(),
            rotate: 0.0,
            translate_x: 0.0,
            translate_y: 0.0,
            scale: 1.0,
            scale_x: 1.0,
            scale_y: 1.0,
        });
        // 无 bg 的可交互命中框：必须可点。
        dl.hitboxes.push((100.0, 200.0, 50.0, 25.0, 7, "onclick".into(), false, ClipRect::default(), String::new()));

        // 部分越界命中框（右下角 20x10 逻辑像素在窗外）：裁剪到窗口物理边界（500x450）。
        dl.hitboxes.push((240.0, 220.0, 40.0, 40.0, 9, "onclick".into(), false, ClipRect::default(), String::new()));

        let rects = region_rects(&dl, 2.0, 500, 450);
        assert_eq!(rects.len(), 3, "透明容器与 opacity=0 剔除；bg 内容 + 命中框 + 裁剪命中框保留");
        assert_eq!(rects[0], crate::passthrough::InputRect { x: 20, y: 40, w: 60, h: 80 });
        assert_eq!(rects[1], crate::passthrough::InputRect { x: 200, y: 400, w: 100, h: 50 });
        assert_eq!(rects[2], crate::passthrough::InputRect { x: 480, y: 440, w: 20, h: 10 }, "越界部分裁掉");
    }
}

#[cfg(test)]
mod border_alpha_tests {
    use super::Renderer;

    /// 描边 alpha = border 色 alpha × 节点 opacity，绝不硬编码 255。
    /// 回归：Modal 发丝高光 #ffffff14 曾因硬编码 255 被画成纯白实线。
    #[test]
    fn border_draw_alpha_preserves_hairline_alpha() {
        let hairline_a = 0x14u8; // #ffffff14 的 alpha = 20/255 ≈ 8%
        // 全不透明节点：alpha 原样保留，不是 255。
        assert_eq!(Renderer::border_draw_alpha(hairline_a, 1.0), 20.0);
        // 半透明节点：两者相乘（舍入误差内）。
        assert!((Renderer::border_draw_alpha(hairline_a, 0.5) - 10.0).abs() < 0.001);
        assert!((Renderer::border_draw_alpha(0x66, 0.5) - 51.0).abs() < 0.001);
        // 完全透明节点不画描边。
        assert_eq!(Renderer::border_draw_alpha(hairline_a, 0.0), 0.0);
        // 不透明描边色（无 alpha 通道）仍是 255。
        assert_eq!(Renderer::border_draw_alpha(255, 1.0), 255.0);
    }

    #[test]
    fn border_draw_alpha_clamps_node_opacity() {
        // opacity 越界不得放大描边 alpha。
        assert_eq!(Renderer::border_draw_alpha(200, 1.5), 200.0);
        assert_eq!(Renderer::border_draw_alpha(200, -0.3), 0.0);
    }
}

#[cfg(test)]
mod scrollbar_fade_tests {
    use super::scrollbar_target_alpha;

    /// P1-1 回归：滚动条必须在 idle 1.2~1.7s 淡出，1.7s 后归零。
    /// 旧实现把 alpha 计算关在 need_rebuild 内，静止帧永不重算 → 永远停在 1.0。
    #[test]
    fn fades_out_after_idle_and_reaches_zero() {
        assert_eq!(scrollbar_target_alpha(0, true), 1.0);
        assert_eq!(scrollbar_target_alpha(1199, true), 1.0);
        // 淡出段严格递减。
        let mid = scrollbar_target_alpha(1450, true);
        assert!(mid > 0.0 && mid < 1.0, "淡出中段应介于 0 与 1：{}", mid);
        assert!(scrollbar_target_alpha(1600, true) < mid, "淡出应单调递减");
        // 1.7s 后归零——这是旧实现永远到不了的状态。
        assert_eq!(scrollbar_target_alpha(1700, true), 0.0);
        assert_eq!(scrollbar_target_alpha(5000, true), 0.0);
    }

    #[test]
    fn no_bar_always_zero() {
        assert_eq!(scrollbar_target_alpha(0, false), 0.0);
        assert_eq!(scrollbar_target_alpha(1000, false), 0.0);
    }
}

#[cfg(test)]
mod web_baseline_calib_tests {
    use super::{web_baseline_calib, WEB_SINGLE_LINE_BASELINE_CALIB};

    /// 单行文字按字号线性上移校准（对齐 web/CSS normal line-height）。
    #[test]
    fn single_line_calibrates_proportional_to_size() {
        let c = web_baseline_calib(1, 16.0, 1.0);
        assert!((c - WEB_SINGLE_LINE_BASELINE_CALIB * 16.0).abs() < 1e-6);
        // 20px 的上移量应大于 16px（线性）。
        assert!(web_baseline_calib(1, 20.0, 1.0) > c);
        // 高 DPI 按 scale 放大。
        assert!((web_baseline_calib(1, 16.0, 2.0) - 2.0 * c).abs() < 1e-6);
    }

    /// 多行文字不校准（行距差异属布局语义，偏移无效）。
    #[test]
    fn multiline_never_calibrates() {
        assert_eq!(web_baseline_calib(2, 16.0, 1.0), 0.0);
        assert_eq!(web_baseline_calib(5, 20.0, 1.0), 0.0);
    }
}

#[cfg(test)]
mod frame_text_tests {
    use super::*;

    /// 阶段 1b：`compile_exec` 把统一命令流按 Paint Order 编译成执行段。
    /// 锁定三条契约：① 连续 Quad 合并、遇 Text/LayerEnd 冲刷；② 选区背景
    /// 归属到对应文字且排在其字形之前；③ 每段 slot 独立（单缓冲约束）；
    /// ④ scrollbar/inspector 尾段追加在最后。
    #[test]
    fn compile_exec_orders_segments_and_assigns_distinct_slots() {
        let commands = vec![
            PaintCommand::Quad(0),
            PaintCommand::Text(0), // 带 selection
            PaintCommand::Quad(1),
            PaintCommand::Text(1),
            PaintCommand::LayerEnd,
            PaintCommand::Quad(2),
            PaintCommand::Text(2),
            PaintCommand::LayerEnd,
        ];
        let shape_ranges = vec![(0usize, 3usize), (3, 4), (4, 5)];
        let sel_ranges = vec![Some((5usize, 6usize)), None, None];
        let spec_map = vec![Some(0usize), Some(1usize), Some(2usize)];
        let segs = Renderer::compile_exec(
            &commands, &shape_ranges, &sel_ranges, &spec_map,
            None, Some((6, 7)), 3, 4,
        );

        let expected = vec![
            ExecSeg::Prim { start: 0, end: 3, slot: 0 }, // Quad0
            ExecSeg::Prim { start: 5, end: 6, slot: 1 }, // text0 选区
            ExecSeg::Text { start: 0, end: 1, slot: 2 }, // text0 字形
            ExecSeg::Prim { start: 3, end: 4, slot: 3 }, // Quad1
            ExecSeg::Text { start: 1, end: 2, slot: 4 }, // text1
            ExecSeg::Prim { start: 4, end: 5, slot: 5 }, // Quad2
            ExecSeg::Text { start: 2, end: 3, slot: 6 }, // text2
            ExecSeg::Prim { start: 6, end: 7, slot: 7 }, // inspector prim 尾段
            ExecSeg::Text { start: 3, end: 4, slot: 8 }, // inspector 文字尾段
        ];
        assert_eq!(segs, expected, "执行段顺序/slot 分配不符预期");

        // 每段 slot 独立（glyphon/wgpu 单顶点缓冲约束）。
        let mut slots: Vec<usize> = segs.iter().map(|s| match *s {
            ExecSeg::Prim { slot, .. } | ExecSeg::Text { slot, .. } => slot,
        }).collect();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), segs.len(), "所有执行段必须独占 slot");
    }

    /// 阶段 1b：`compile_exec` 覆盖完整性——每个非空 shape prim 区间恰好被
    /// 一个 Prim 段覆盖，每个 spec 恰好被一个 Text 段覆盖，无遗漏无重复。
    #[test]
    fn compile_exec_covers_all_prims_and_specs() {
        let commands = vec![
            PaintCommand::Quad(0), PaintCommand::Quad(1),
            PaintCommand::Text(0), PaintCommand::Text(1),
            PaintCommand::LayerEnd,
        ];
        // shape0 零尺寸（空区间）——应被跳过；shape1 有效。
        let shape_ranges = vec![(0usize, 0usize), (0, 2)];
        let sel_ranges = vec![None, None];
        let spec_map = vec![Some(0usize), None]; // text1 缺字形被跳过
        let segs = Renderer::compile_exec(
            &commands, &shape_ranges, &sel_ranges, &spec_map, None, None, 2, 2,
        );
        assert_eq!(segs, vec![
            ExecSeg::Prim { start: 0, end: 2, slot: 0 },
            ExecSeg::Text { start: 0, end: 1, slot: 1 },
        ], "空 shape / 缺字形 spec 不得产生执行段");
    }

    /// 手编 GRX1 帧：root Div + 一个 Text 子节点（内容参数化）。
    /// 编码手法与 binprotocol::tests::valid_frame 同源（对齐 Go serialize_bin.go）。
    fn encode_text_frame(text: &str) -> Vec<u8> {
        const HEADER: usize = 24;
        const NODE_SZ: usize = 32;
        const PROP_SZ: usize = 12;
        const MAGIC: u32 = 0x3158_5247;
        fn put32(b: &mut [u8], o: usize, v: u32) {
            b[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        fn pool_str(buf: &mut Vec<u8>, s: &str) -> u32 {
            let off = buf.len() as u32;
            buf.extend_from_slice(&(s.len() as u16).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
            off
        }
        let mut pool = Vec::new();
        let kind_root = pool_str(&mut pool, "div");
        let id_root = pool_str(&mut pool, "root");
        let empty = pool_str(&mut pool, "");
        let kind_text = pool_str(&mut pool, "#text");
        let id_t = pool_str(&mut pool, "t1");
        let text_off = pool_str(&mut pool, text);
        let k_fs = pool_str(&mut pool, "font-size");
        let v_fs = pool_str(&mut pool, "24");
        let k_color = pool_str(&mut pool, "color");
        let v_color = pool_str(&mut pool, "#ff0000");

        let mut root = vec![0u8; NODE_SZ];
        root[0] = 1; // Div
        put32(&mut root, 4, kind_root);
        put32(&mut root, 8, id_root);
        put32(&mut root, 12, empty);
        put32(&mut root, 24, 0xFFFF_FFFF); // parent = none
        let mut tnode = vec![0u8; NODE_SZ];
        tnode[0] = 2; // Text
        put32(&mut tnode, 4, kind_text);
        put32(&mut tnode, 8, id_t);
        put32(&mut tnode, 12, text_off);
        // 显式把 font-size / color 两个属性挂到文本节点（GRX1：prop_start u32@16,
        // prop_count u16@20）。此前两字段留空=0，导致 #ff0000 未生效、文字退回
        // 默认继承色——测试因此隐式依赖"默认色是亮色"，改黑后失效。
        put32(&mut tnode, 16, 0); // prop_start = 0
        tnode[20..22].copy_from_slice(&2u16.to_le_bytes()); // prop_count = 2
        put32(&mut tnode, 24, 0); // parent = node 0
        let mut prop0 = vec![0u8; PROP_SZ];
        put32(&mut prop0, 0, k_fs);
        put32(&mut prop0, 4, v_fs);
        let mut prop1 = vec![0u8; PROP_SZ];
        put32(&mut prop1, 0, k_color);
        put32(&mut prop1, 4, v_color);

        let total = HEADER + 2 * NODE_SZ + 2 * PROP_SZ + pool.len();
        let mut buf = vec![0u8; total];
        put32(&mut buf, 0, MAGIC);
        put32(&mut buf, 4, 160); // width
        put32(&mut buf, 8, 60); // height
        put32(&mut buf, 12, 2); // node_count
        put32(&mut buf, 16, 2); // prop_count
        put32(&mut buf, 20, pool.len() as u32);
        let mut o = HEADER;
        for seg in [&root, &tnode, &prop0, &prop1] {
            buf[o..o + seg.len()].copy_from_slice(seg);
            o += seg.len();
        }
        buf[o..].copy_from_slice(&pool);
        buf
    }

    /// 无 GPU adapter 的环境（部分 CI 容器）优雅跳过：本模块验证的是真实
    /// GPU 文本管线，CPU 环境下断言无意义。
    fn make_renderer() -> Option<Renderer> {
        if crate::gx_offscreen_available() == 0 {
            eprintln!("[skip] no GPU adapter, frame_text_tests skipped");
            return None;
        }
        let provider = std::sync::Arc::new(OffscreenProvider::new(160, 60, 1.0));
        Some(pollster::block_on(Renderer::new(provider)))
    }

    /// P4.7 契约回归：FrameText 载荷必须随帧自洽——两帧各自持有自己的
    /// shaped Buffer，绝不能共享（旧竞态的根源是单一共享顶点缓冲）。
    #[test]
    fn frame_text_payload_tracks_frame_content() {
        let Some(mut r) = make_renderer() else { return };
        assert!(r.apply_frame(&encode_text_frame("AAA")));
        let (_, ta) = r.prepare().expect("prepare A");
        assert_eq!(ta.specs.len(), 1, "应有 1 条文本规格");
        assert!(r.apply_frame(&encode_text_frame("BBB")));
        let (_, tb) = r.prepare().expect("prepare B");
        assert_eq!(tb.specs.len(), 1);
        assert!(
            !std::sync::Arc::ptr_eq(&ta.specs[0].buffer, &tb.specs[0].buffer),
            "不同帧文本载荷不得共享同一 shaped Buffer"
        );
    }

    /// 像素级回归：prepare → render_offscreen_rgba 走「载荷随帧 + prepare/render
    /// 配对」管线后，文字必须真实画上且逐帧自洽。若有人把文本渲染退回共享
    /// 缓冲设计（或 atlas 驱逐在途字形），a==c（文字丢失）即测试失败。
    #[test]
    fn offscreen_render_uses_per_frame_text_payload() {
        let Some(mut r) = make_renderer() else { return };
        assert!(r.apply_frame(&encode_text_frame("AAA")));
        let (fa, ta) = r.prepare().expect("prepare A");
        let a = r
            .render_offscreen_rgba(&fa, &ta)
            .expect("offscreen A");
        assert!(r.apply_frame(&encode_text_frame("BBB")));
        let (fb, tb) = r.prepare().expect("prepare B");
        let b = r
            .render_offscreen_rgba(&fb, &tb)
            .expect("offscreen B");
        assert!(r.apply_frame(&encode_text_frame("")));
        let (fc, tc) = r.prepare().expect("prepare C");
        let c = r
            .render_offscreen_rgba(&fc, &tc)
            .expect("offscreen empty");
        assert_eq!(a.len(), b.len());
        assert_ne!(a, b, "不同文本帧渲染结果必须不同");
        assert_ne!(a, c, "带文字帧不得渲染成空白（文字丢失=旧竞态症状）");
        assert_ne!(b, c, "带文字帧不得渲染成空白（文字丢失=旧竞态症状）");
    }

    /// 多行文本可见性回归（实测踩坑）：容器偏窄导致文本被折行
    /// （demo 徽章 "LIVE"→"LIV\\nE"、输入框 "operator"→"operato\\nr"、
    /// 按钮 "CLEAR"→"CLEA\\nR"），折行后的多行文本在窗口路径整体不可见。
    /// 本测试离屏复现同链路：20 字符 @24px ≈ 280px，必然折成 2 行，
    /// 两行字形都应画上（红色像素行应分布为 ≥2 个分离的行带）。
    #[test]
    fn multiline_wrapped_text_renders_all_lines() {
        let Some(mut r) = make_renderer() else { return };
        // 用带空格的文本保证 word-break:normal（默认整词不硬断）下仍会折成多行，
        // 维持本用例"折行文本两行都可见"的意图。
        assert!(r.apply_frame(&encode_text_frame("AAAA BBBB CCCC")));
        let (f, t) = r.prepare().expect("prepare");
        assert_eq!(t.specs.len(), 1);
        // 临时诊断：specs 几何 + shaped buffer 的行/字形分布。
        {
            let s = &t.specs[0];
            eprintln!(
                "[multiline-dbg] left={} top={} scale={} bounds={:?} lines={}",
                s.left, s.top, s.scale, s.bounds,
                s.buffer.lines.len(),
            );
            for (i, line) in s.buffer.lines.iter().enumerate() {
                let (runs, glyphs) = line.layout_opt().map(|runs| {
                    (
                        runs.len(),
                        runs.iter().map(|run| run.glyphs.len()).sum::<usize>(),
                    )
                }).unwrap_or((0, 0));
                eprintln!("[multiline-dbg] line {i}: runs={runs} glyphs={glyphs}");
            }
        }
        let rgba = r.render_offscreen_rgba(&f, &t).expect("offscreen");
        let (w, h) = (160usize, 60usize);
        assert_eq!(rgba.len(), w * h * 4);
        // 含红色文本像素的行号集合（文本显式设 #ff0000 vs 深底 #0b1020；
        // 用 r 高、g/b 低的红色判定，与 encode_text_frame 的 color 属性一致，
        // 不再依赖默认继承色是亮色这一隐含假设）。
        let mut rows = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                if rgba[i] > 140 && rgba[i + 1] < 80 && rgba[i + 2] < 80 {
                    rows.push(y);
                    break;
                }
            }
        }
        // 行带数：相邻行合并后应 ≥2（折行文本至少两行字形都可见）。
        let mut bands = 0usize;
        let mut prev: Option<usize> = None;
        for y in &rows {
            match prev {
                Some(p) if *y == p + 1 => {}
                _ => bands += 1,
            }
            prev = Some(*y);
        }
        assert!(
            bands >= 2,
            "折行文本两行都应可见：red rows={:?} bands={}",
            rows,
            bands
        );
    }

    /// 回归：没播放时滚动"滚一下就不动 / 滚动条消失"。
    /// 根因——tick_scroll 推进惯性、写回 scroll-top 后没有置 frame_dirty，
    /// prepare 的 need_rebuild 不含滚动位置变化，惯性帧沿用旧 DisplayList，
    /// 画面冻结在滚轮当下那一帧。播放时 Go 每帧发帧 apply_frame 置脏恰好掩盖，
    /// 没播放时暴露。此测试锁定契约：只要惯性推进产生可见变化，必须置脏。
    #[test]
    fn tick_scroll_marks_frame_dirty_while_fling_active() {
        let Some(mut r) = make_renderer() else { return };
        // 造一个仍在进行中的惯性：max=1000，初速 480px/s（一次 40px 滚轮）。
        let now = r.anim_origin.elapsed().as_secs_f64();
        let mut fling = crate::scroll_physics::ScrollFling::new(0.0, 0.0, 1000.0, 260.0, now);
        fling.kick(40.0, now);
        assert!(fling.is_active(), "前置条件：惯性应处于活跃态");
        r.scroll_flings.insert(777, fling);
        // 模拟静止场景：无新帧、无动画、滚动条 alpha 稳定 → frame_dirty 必须是
        // 本帧滚动位置变化的唯一重建触发源。
        r.frame_dirty = false;
        assert!(r.tick_scroll(), "活跃惯性帧应推进");
        assert!(
            r.frame_dirty,
            "惯性推进必须置 frame_dirty，否则 need_rebuild=false 沿用旧帧，画面冻结"
        );
    }
}
