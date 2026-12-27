//! Wgpu quad 渲染后端（feature `gpu`）。
//!
//! 三端统一：一份 WGSL 同时服务 Vulkan（Linux/Android）、Metal（macOS）、
//! DX12（Windows），由打包目标决定后端，无 per-platform 图形代码。
//!
//! 管线：
//!   - quad 管线：instanced，SDF 圆角矩形（纯色/描边环/线性渐变）。
//!     渐变色标经 uniform 表（每帧 write_buffer），instance 只带索引。
//!   - tex 管线：instanced，纹理四边形（图片/视频/canvas 光栅）+ 圆角遮罩。
//!   - 批次：连续同裁剪 + 同类型（+ 同纹理 id）的图元合并为一个 instanced
//!     批次；批次按文档序重放（先画后覆盖），切换批次时更新 scissor /
//!     pipeline / bind group。
//!   - 混合：预乘 alpha（PREMULTIPLIED_ALPHA_BLENDING），gamma 空间——
//!     表面格式 Bgra8Unorm（写入即显示，与 CPU 后端/tiny-skia 同口径）。

use crate::{GpuFrame, Prim, Grad, MAX_GRADIENTS, MAX_STOPS};
use raw_window_handle::{RawDisplayHandle, RawWindowHandle};
use std::cell::Cell;
use std::collections::HashMap;

/// wgpu 后端选择。默认保持 wgpu 原始行为（各后端自动选择）。
/// 环境变量 GX_GPU_BACKEND=vulkan|gl|dx12|default 可强制指定，仅用于
/// 诊断/兜底。历史注记：wgpu 25 的 Dx12 绑定堆路径曾有 naga HLSL 翻译
/// panic（gfx-rs/wgpu#7638，GTX 1050 Ti 实测必现），升级 wgpu 30 后已根治，
/// 2026-12-07 实测 vulkan/dx12/gl 三后端离屏渲染全部通过。
/// 设备描述统一构造：memory_hints 用 MemoryUsage（省内存优先）。
///
/// 背景：wgpu 默认 Performance 倾向用大块 sub-allocated 显存块换性能，
/// 常驻工具类进程（工具条/贴图/编辑器每个都是一个独立进程）里这会
/// 显著抬高 RSS。MemoryUsage 让分配器用小块直分配，实测对渲染吞吐
/// 无感知影响（UI 场景每帧图元量小），真实 GPU 机器上每进程可省
/// 数 MB 常驻；llvmpipe 软渲染下中性。
pub fn gx_device_descriptor() -> wgpu::DeviceDescriptor<'static> {
    wgpu::DeviceDescriptor {
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        ..Default::default()
    }
}

pub fn gx_gpu_backend_env_override() -> wgpu::InstanceDescriptor {
    let desc = wgpu::InstanceDescriptor::new_without_display_handle();
    match std::env::var("GX_GPU_BACKEND").as_deref() {
        Ok("vulkan") => wgpu::InstanceDescriptor { backends: wgpu::Backends::VULKAN, ..desc },
        Ok("gl") => wgpu::InstanceDescriptor { backends: wgpu::Backends::GL, ..desc },
        Ok("dx12") => wgpu::InstanceDescriptor { backends: wgpu::Backends::DX12, ..desc },
        Ok("metal") => wgpu::InstanceDescriptor { backends: wgpu::Backends::METAL, ..desc },
        _ => {
            // 平台默认收紧：避免 wgpu Backends::all() 在 Windows 额外加载
            // Vulkan ICD、在 macOS 额外加载 GL/ANGLE（每个都是独立映射的
            // 驱动库，直接抬高每进程常驻 RSS）。Linux 保留 VULKAN|GL：
            // 无 GPU/精简环境常靠 GL 兜底。
            #[cfg(target_os = "windows")]
            let backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN;
            #[cfg(target_os = "macos")]
            let backends = wgpu::Backends::METAL;
            #[cfg(not(any(target_os = "windows", target_os = "macos")))]
            let backends = wgpu::Backends::VULKAN | wgpu::Backends::GL;
            wgpu::InstanceDescriptor { backends, ..desc }
        }
    }
}

/// quad 每实例 16 个 f32（4×vec4，64B）。quad 路径逐字节不变——glyph 化不碰 quad。
const INST_FLOATS: usize = 16;
/// tex 每实例 20 个 f32（5×vec4，80B）：前 4 个 vec4 与旧布局完全一致，新增
/// 第 5 个 vec4 = tint RGBA(0..255)，flags.w 复用为 glyph kind 标记
/// （0=普通纹理，1=Mask 字形，2=Color 字形）。普通 Tex 写 tint=[255;4]/kind=0，
/// 行为与旧版逐像素一致。仅 tex pipeline 用此布局，quad pipeline 仍用 16f32。
const TEX_INST_FLOATS: usize = 20;
/// glyph kind 编码（写入 TexIn.flags.w）。
const GLYPH_KIND_TEX: f32 = 0.0;
const GLYPH_KIND_MASK: f32 = 1.0;
const GLYPH_KIND_COLOR: f32 = 2.0;

/// 渐变 uniform 表：64 个渐变 × 8 槽 × (pos,r,g,b) + (a,·,·,·)。
const GRAD_TABLE_FLOATS: usize = MAX_GRADIENTS * MAX_STOPS * 4 * 2;

/// 一个 instanced 批次：同 clip、同管线类型、同纹理（tex）的连续图元。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Batch {
    clip: [f32; 4],
    is_tex: bool,
    tex_id: u32,
    start: u32,
    count: u32,
}

/// GPU quad 渲染器。device/queue/surface 由调用方持有（Rust 后端要在同一
/// render pass 里叠加 glyphon 文本；C ABI 独立呈现见 capi.rs）。
pub struct QuadGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    quad_pipeline: wgpu::RenderPipeline,
    tex_pipeline: wgpu::RenderPipeline,
    quad_buf: wgpu::Buffer,
    tex_buf: wgpu::Buffer,
    grad_buf: wgpu::Buffer,
    grad_bind: wgpu::BindGroup,
    /// 视口尺寸 uniform（像素 → NDC），quad 用 binding1 / tex 用 binding2 共享此 buffer。
    screen_buf: wgpu::Buffer,
    /// 上一次 prepare_screen 写入的视口尺寸；尺寸未变跳过写入，省掉每帧一次 upload。
    /// 用 Cell 让 prepare_screen 只需 &self（分层预写时逐层 iter() 调用）。
    screen_cache: Cell<Option<(u32, u32)>>,
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// 纹理注册表：id → (texture, bind_group, content key, width, height, premul)。
    /// 尺寸与 premul 随纹理常驻：Prim::Tex 只带 id/uv，跨帧复用时本帧 uploads
    /// 不含该 id，实例构造必须从缓存取这两个值填 WGSL 的 misc.zw / flags.x。
    textures: HashMap<u32, (wgpu::Texture, wgpu::BindGroup, u64, f32, f32, f32)>,
    quad_cap: usize,
    tex_cap: usize,
    /// 每帧实例构建的临时缓冲，跨帧复用避免高刷下的反复堆分配
    /// （quad_inst/tex_inst/渐变表各可达数十 KB，batches/grad_index 每帧 new）。
    scratch: DrawScratch,
}

/// draw() 实例构建阶段的跨帧复用缓冲。draw 在 render 线程持锁串行执行，
/// 无并发访问，可安全复用；每帧只 clear 容量保留。
#[derive(Default)]
struct DrawScratch {
    quad_inst: Vec<f32>,
    tex_inst: Vec<f32>,
    batches: Vec<Batch>,
    grad_table: Vec<f32>,
    grad_index: HashMap<u64, u32>,
}

impl QuadGpu {
    /// 创建管线。`format` 为目标表面格式（约定 Bgra8Unorm）。
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let prof = std::env::var_os("GX_BOOT_PROFILE").is_some();
        let t = std::time::Instant::now();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gx-quad"),
            source: wgpu::ShaderSource::Wgsl(WGSL.into()),
        });
        if prof { eprintln!("[boot]   shader_module: {:.2}ms", t.elapsed().as_secs_f64()*1000.0); }
        // ---- quad 管线 ----
        let grad_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gx-grad-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new((GRAD_TABLE_FLOATS * 4) as u64),
                    },
                    count: None,
                },
                // quad 顶点着色器读视口尺寸做像素→NDC 变换。
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });
        let grad_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gx-grad-table"),
            size: (GRAD_TABLE_FLOATS * 4) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let screen_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gx-screen"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let grad_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gx-grad-bind"),
            layout: &grad_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: grad_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: screen_buf.as_entire_binding() },
            ],
        });
        let quad_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gx-quad-pl"),
            bind_group_layouts: &[Some(&grad_bgl)],
            immediate_size: 0,
        });
        let t = std::time::Instant::now();
        let quad_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gx-quad-pipeline"),
            layout: Some(&quad_pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("quad_vs"),
                compilation_options: Default::default(),
                buffers: &[Some(inst_layout())],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("quad_fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            cache: None,
            multiview_mask: None,
        });
        if prof { eprintln!("[boot]   quad_pipeline: {:.2}ms", t.elapsed().as_secs_f64()*1000.0); }
        // ---- tex 管线 ----
        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gx-tex-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                // tex 顶点着色器读视口尺寸做像素→NDC（与 quad 共享 screen_buf）。
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let tex_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gx-tex-pl"),
            bind_group_layouts: &[Some(&tex_bgl)],
            immediate_size: 0,
        });
        let t = std::time::Instant::now();
        let tex_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gx-tex-pipeline"),
            layout: Some(&tex_pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("tex_vs"),
                compilation_options: Default::default(),
                buffers: &[Some(tex_inst_layout())],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("tex_fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            cache: None,
            multiview_mask: None,
        });
        if prof { eprintln!("[boot]   tex_pipeline: {:.2}ms", t.elapsed().as_secs_f64()*1000.0); }
        let quad_buf = empty_buffer(&device, 1);
        let tex_buf = empty_buffer(&device, 1);
        QuadGpu {
            device, queue,
            quad_pipeline, tex_pipeline,
            quad_buf, tex_buf,
            grad_buf, grad_bind, screen_buf, tex_bgl, sampler,
            screen_cache: Cell::new(None),
            textures: HashMap::new(),
            quad_cap: 0,
            tex_cap: 0,
            scratch: DrawScratch::default(),
        }
    }

    /// 上传/更新纹理（按 id + key 去重；内容未变时跳过 GPU 拷贝）。
    pub fn sync_textures(&mut self, frame: &GpuFrame) {
        for up in &frame.uploads {
            let w = up.w.max(1);
            let h = up.h.max(1);
            let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
            let need = (w * h * 4) as usize;

            // 内容未变：跳过（静止帧的 canvas/图片命中这里）。
            if self.textures.get(&up.id).map(|(_, _, k, _, _, _)| *k == up.key).unwrap_or(false) {
                continue;
            }

            // 关键性能路径：视频帧的 content key 每帧都变（frame_seq 递增），
            // 旧实现每帧 create_texture + create_view + create_bind_group + to_vec
            // 深拷整帧，再淘汰旧纹理——1080p@30fps 就是每秒 30 次纹理对象重建
            // + 近 1GB/s 内存拷贝，集显/软件渲染上直接卡成"一帧一帧"。
            // 正确做法：同 id 且尺寸未变时复用已有 texture/bindgroup，只 write_texture
            // 更新像素。wgpu 的 write_texture 会把数据 memcpy 进 staging buffer，
            // 因此直接传 &up.data[..need] 切片，省掉中间的 Vec 深拷贝。
            let reusable = self
                .textures
                .get(&up.id)
                .map(|(_, _, _, tw, th, _)| *tw == w as f32 && *th == h as f32)
                .unwrap_or(false);
            if !reusable {
                // 首次出现或尺寸变化：新建 texture + view + bindgroup。
                let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("gx-tex"),
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
                let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("gx-tex-bind"),
                    layout: &self.tex_bgl,
                    entries: &[
                        wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                        wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                        wgpu::BindGroupEntry { binding: 2, resource: self.screen_buf.as_entire_binding() },
                    ],
                });
                self.textures.insert(
                    up.id,
                    (tex, bind, up.key, w as f32, h as f32, if up.premul { 1.0 } else { 0.0 }),
                );
            }

            // 取（新建或复用的）texture 引用更新像素 + key。
            let tex = &self.textures.get(&up.id).unwrap().0;
            // 数据不足时按零填充对齐（防御性：协议保证 w*h*4）。
            // 复用路径直接切片零拷贝；不足的异常帧才分配补齐。
            let padded: Vec<u8>;
            let data: &[u8] = if up.data.len() >= need {
                &up.data[..need]
            } else {
                padded = {
                    let mut d = Vec::with_capacity(need);
                    d.extend_from_slice(&up.data);
                    d.resize(need, 0);
                    d
                };
                &padded
            };
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(w * 4),
                    rows_per_image: Some(h),
                },
                size,
            );
            self.textures.get_mut(&up.id).unwrap().2 = up.key;
        }
        // P3-7：淘汰本帧不再引用的纹理，避免 canvas 换 id / 视频切源 / 图片
        // 列表滚动时旧纹理永久占显存。活跃集 = 本帧 uploads ∪ prims 中 Tex.id
        // ——后者必须包含：跨帧复用的纹理本帧不在 uploads 里（见 textures 字段注释），
        // 但仍被 prim 引用、实例构造要从缓存取尺寸/premul。
        // 安全性：sync_textures 在每帧 draw 开头调用，此时上一帧已 present 完成、
        // 本帧尚未使用任何纹理，drop 未被本帧引用的纹理不会影响在途 bind group。
        let mut active: std::collections::HashSet<u32> =
            frame.uploads.iter().map(|u| u.id).collect();
        for p in &frame.prims {
            match p {
                Prim::Tex(t) => { active.insert(t.id); }
                Prim::Glyph(g) => { active.insert(g.atlas_id); }
                Prim::Quad(_) => {}
            }
        }
        self.textures.retain(|id, _| active.contains(id));
    }

    /// 预写视口尺寸 uniform（像素 → NDC）。**必须在 begin_render_pass 之前调用**。
    ///
    /// `queue.write_buffer` 是队列级操作：写入被暂存，在 submit 时以命令形式插入，
    /// 不保证被"当前正在录制的 pass"看到（DX12 / WARP 实测 shader 读到 0，导致
    /// quad 全部被裁到屏幕外，只剩背景色）。因此宿主必须在开 pass 前调用本方法。
    ///
    /// 带缓存：screen_buf 内容只取决于 (w,h)，尺寸未变则跳过 upload。
    pub fn prepare_screen(&self, frame: &GpuFrame) {
        let wh = (frame.w.max(1), frame.h.max(1));
        if self.screen_cache.get() == Some(wh) {
            return;
        }
        self.queue.write_buffer(
            &self.screen_buf,
            0,
            bytes_of(&[wh.0 as f32, wh.1 as f32, 0.0, 0.0]),
        );
        self.screen_cache.set(Some(wh));
    }

    /// 把一帧 quad/纹理图元渲染进给定 render pass（pass 已 Clear 为清屏色）。
    /// 调用方在同一 pass 后续叠加 glyphon 文本。
    pub fn draw(&mut self, pass: &mut wgpu::RenderPass<'_>, frame: &GpuFrame) {
        self.draw_range(pass, frame, 0, frame.prims.len());
    }

    /// 只绘制 frame.prims[start..end] 区间（分层绘制：每层 quad 由独立 QuadGpu
    /// 实例调用本方法，避免同 pass 多次写同一顶点缓冲互相覆盖）。sync_textures
    /// 仍消费整帧 uploads，保证该层引用的纹理已上传。
    pub fn draw_range(
        &mut self,
        pass: &mut wgpu::RenderPass<'_>,
        frame: &GpuFrame,
        start: usize,
        end: usize,
    ) {
        self.sync_textures(frame);
        let start = start.min(frame.prims.len());
        let end = end.min(frame.prims.len()).max(start);
        if start == end {
            return;
        }
        let w = frame.w as f32;
        let h = frame.h as f32;
        // screen uniform 兜底写入：正常路径由宿主在 begin_render_pass 之前调
        // prepare_screen（见 lib.rs::present_loop / render.rs 各出口）；这里保留
        // 兜底是为了不破坏仍在 pass 内直接调 draw() 的 Offscreen/测试路径。
        // 宿主已预写时缓存命中，此处不重复 upload。
        self.prepare_screen(frame);

        // ---- 构建实例数据与批次表（单遍，保文档序）----
        // 临时缓冲跨帧复用：每帧只 clear 长度、保留堆容量。渐变表不再每帧
        // 分配+清零 16KB——write_grad 覆盖本帧引用的槽位，shader 仅按 instance
        // 里的 gi 索引读取，未引用槽位是死数据，不清零也安全。
        let DrawScratch {
            ref mut quad_inst,
            ref mut tex_inst,
            ref mut batches,
            ref mut grad_table,
            ref mut grad_index,
        } = self.scratch;
        quad_inst.clear();
        tex_inst.clear();
        batches.clear();
        grad_index.clear();
        if grad_table.is_empty() {
            grad_table.resize(GRAD_TABLE_FLOATS, 0.0);
        }
        let mut grad_count = 0usize;

        let mut cur: Option<Batch> = None;
        let flush = |cur: &mut Option<Batch>, batches: &mut Vec<Batch>| {
            if let Some(b) = cur.take() {
                if b.count > 0 {
                    batches.push(b);
                }
            }
        };
        for prim in &frame.prims[start..end] {
            match prim {
                Prim::Quad(q) => {
                    if cull(q.rect, w, h) {
                        continue;
                    }
                    let clip = q.clip;
                    let (gi, sn) = match &q.grad {
                        Some(g) => {
                            let key = grad_key(g);
                            let idx = if let Some(x) = grad_index.get(&key) {
                                *x
                            } else if grad_count < MAX_GRADIENTS {
                                let idx = grad_count as u32;
                                write_grad(grad_table, grad_count, g);
                                grad_index.insert(key, idx);
                                grad_count += 1;
                                idx
                            } else {
                                u32::MAX // 渐变表满：退化为纯色（见 README 边界）
                            };
                            (idx, g.stops.len().min(MAX_STOPS) as f32)
                        }
                        None => (u32::MAX, 0.0),
                    };
                    let dir = q.grad.as_ref().map(|g| (g.dx, g.dy)).unwrap_or((0.0, 0.0));
                    // misc.zw 复用：渐变四边形携带 dir；描边环（border>0）携带 arc 扇区，
                    // 二者互斥（描边环无渐变），故可共用两个 spare 通道，零 ABI/layout 改动。
                    let (mz, mw) = if q.border > 0.0 { (q.arc[0], q.arc[1]) } else { (dir.0, dir.1) };
                    let same_batch = cur.as_ref().map(|b| {
                        !b.is_tex && b.tex_id == 0 && same_clip(b.clip, clip)
                    }).unwrap_or(false);
                    if !same_batch {
                        flush(&mut cur, batches);
                        let start = (quad_inst.len() / INST_FLOATS) as u32;
                        cur = Some(Batch { clip, is_tex: false, tex_id: 0, start, count: 0 });
                    }
                    let b = cur.as_mut().unwrap();
                    quad_inst.extend_from_slice(&[
                        q.rect[0], q.rect[1], q.rect[2], q.rect[3],
                        q.color[0], q.color[1], q.color[2], q.color[3],
                        q.radius, q.border, mz, mw,
                        gi as f32, sn, q.rotate, q.corner_pow, // grad.z=rotate 度, grad.w=圆角指数(1.38=continuous)
                    ]);
                    b.count += 1;
                }
                Prim::Tex(t) => {
                    if cull(t.rect, w, h) {
                        continue;
                    }
                    let clip = t.clip;
                    let same_batch = cur.as_ref().map(|b| {
                        b.is_tex && b.tex_id == t.id && same_clip(b.clip, clip)
                    }).unwrap_or(false);
                    if !same_batch {
                        flush(&mut cur, batches);
                        let start = (tex_inst.len() / TEX_INST_FLOATS) as u32;
                        cur = Some(Batch { clip, is_tex: true, tex_id: t.id, start, count: 0 });
                    }
                    // WGSL TexIn: misc=(radius, alpha, tex_w, tex_h)，flags.x=premul。
                    // 尺寸/premul 从纹理缓存取（本帧可能未上传该 id——跨帧复用）。
                    // 此前误填 misc.zw=0 使 shader 的 uv/misc.zw 除以 1，像素级 UV
                    // 被当归一化坐标采样越界 → 所有 canvas 图标不可见。
                    let (tw, th, premul) = self
                        .textures
                        .get(&t.id)
                        .map(|(_, _, _, w, h, p)| (*w, *h, *p))
                        .unwrap_or((1.0, 1.0, 1.0));
                    let b = cur.as_mut().unwrap();
                    // 第 5 个 vec4 = tint，普通纹理填不透明白；flags.w=kind=TEX。
                    // 前 16 f32 与旧布局逐字节一致 → 普通图片行为零回归。
                    tex_inst.extend_from_slice(&[
                        t.rect[0], t.rect[1], t.rect[2], t.rect[3],
                        t.uv[0], t.uv[1], t.uv[2], t.uv[3],
                        t.radius, t.alpha, tw, th,
                        premul, t.rotate, t.corner_pow, GLYPH_KIND_TEX,
                        255.0, 255.0, 255.0, 255.0, // tint RGBA（未用）
                    ]);
                    b.count += 1;
                }
                Prim::Glyph(g) => {
                    // 字形与图片走完全相同的管线/bind group/批次判定；同一 atlas 的
                    // 连续字形（即使中间夹着同 id 的图片）按现有 draw_range 规则合批，
                    // 一旦遇到 Quad 或不同 clip/atlas 即 flush —— 不跨类型合批。
                    if cull(g.rect, w, h) {
                        continue;
                    }
                    let clip = g.clip;
                    let same_batch = cur.as_ref().map(|b| {
                        b.is_tex && b.tex_id == g.atlas_id && same_clip(b.clip, clip)
                    }).unwrap_or(false);
                    if !same_batch {
                        flush(&mut cur, batches);
                        let start = (tex_inst.len() / TEX_INST_FLOATS) as u32;
                        cur = Some(Batch { clip, is_tex: true, tex_id: g.atlas_id, start, count: 0 });
                    }
                    let (tw, th, premul) = self
                        .textures
                        .get(&g.atlas_id)
                        .map(|(_, _, _, w, h, p)| (*w, *h, *p))
                        .unwrap_or((1.0, 1.0, 1.0));
                    let kind = match g.kind {
                        crate::GlyphKind::Mask => GLYPH_KIND_MASK,
                        crate::GlyphKind::Color => GLYPH_KIND_COLOR,
                    };
                    let b = cur.as_mut().unwrap();
                    tex_inst.extend_from_slice(&[
                        g.rect[0], g.rect[1], g.rect[2], g.rect[3],
                        g.uv[0], g.uv[1], g.uv[2], g.uv[3],
                        0.0, g.alpha, tw, th, // mask 字形无圆角：radius=0 → cov_ss 走基础 SDF
                        premul, g.rotate, g.corner_pow, kind,
                        g.color[0], g.color[1], g.color[2], g.color[3], // tint
                    ]);
                    b.count += 1;
                }
            }
        }
        flush(&mut cur, batches);

        // ---- 上传缓冲（不足则扩容重建）----
        if quad_inst.len() > self.quad_cap {
            self.quad_cap = (quad_inst.len() * 2).max(1024 * INST_FLOATS);
            self.quad_buf = empty_buffer(&self.device, self.quad_cap * 4);
        }
        if tex_inst.len() > self.tex_cap {
            self.tex_cap = (tex_inst.len() * 2).max(1024 * TEX_INST_FLOATS);
            self.tex_buf = empty_buffer(&self.device, self.tex_cap * 4);
        }
        if !quad_inst.is_empty() {
            self.queue.write_buffer(&self.quad_buf, 0, bytes_of(quad_inst.as_slice()));
        }
        if !tex_inst.is_empty() {
            self.queue.write_buffer(&self.tex_buf, 0, bytes_of(tex_inst.as_slice()));
        }
        // 大多数帧没有渐变：跳过 16KB 的 write_buffer 上传。GPU 缓冲里残留
        // 上一帧的渐变数据是死数据——本帧所有 quad 的 gi=u32::MAX，shader 不读。
        // 首次有渐变时这段会正常写入。
        if grad_count > 0 {
            self.queue
                .write_buffer(&self.grad_buf, 0, bytes_of(grad_table.as_slice()));
        }

        // ---- 按文档序重放批次 ----
        let mut last_clip: Option<[f32; 4]> = None;
        for b in batches.iter() {
            if last_clip.map(|c| !same_clip(c, b.clip)).unwrap_or(true) {
                last_clip = Some(b.clip);
                set_scissor(pass, b.clip, frame.w, frame.h);
            }
            if b.is_tex {
                let Some((_, bind, _, _, _, _)) = self.textures.get(&b.tex_id) else { continue };
                pass.set_pipeline(&self.tex_pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.set_vertex_buffer(0, self.tex_buf.slice(..));
                pass.draw(0..6, b.start..b.start + b.count);
            } else {
                pass.set_pipeline(&self.quad_pipeline);
                pass.set_bind_group(0, &self.grad_bind, &[]);
                pass.set_vertex_buffer(0, self.quad_buf.slice(..));
                pass.draw(0..6, b.start..b.start + b.count);
            }
        }
        // 批次重放结束：scissor 复位到全屏。上面按批次 clip 设过 scissor，若就此
        // 停住，后续 glyphon 文字（TextRenderer::render 不设 scissor）会被最后一个
        // 批次的 clip 裁掉——分层交替时标题在画布上边界外，整段文字消失。
        // 在 quad 绘制的收尾统一复位，同时覆盖「分层 quad→text 交替」与
        // 「单层 draw() 后接文字」两条路径，新增渲染路径也自动受益。
        pass.set_scissor_rect(0, 0, frame.w.max(1), frame.h.max(1));
    }
}

/// C ABI 独立呈现端：surface 由原始窗口句柄创建（Go CGO / Android NDK），
/// gx_gpu_end 直接渲染整帧并 present。
pub struct Standalone {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    gpu: QuadGpu,
}

impl Standalone {
    /// 从原始窗口句柄创建。句柄语义见 capi.rs 顶部注释。
    pub fn new(w: u32, h: u32, display_ptr: usize, window_ptr: usize) -> Result<Self, String> {
        if window_ptr == 0 {
            return Err("no native window handle (GPU build requires one; use cpu feature for headless)".into());
        }
        let (dh, wh) = platform_handles(display_ptr, window_ptr)?;
        let instance = wgpu::Instance::new(gx_gpu_backend_env_override());
        let surface = unsafe {
            instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: Some(dh),
                raw_window_handle: wh,
            })
        }
        .map_err(|e| format!("create_surface: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))
        .map_err(|e| format!("request_adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&gx_device_descriptor()))
            .map_err(|e| format!("request_device: {e}"))?;
        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| *f == wgpu::TextureFormat::Bgra8Unorm)
            .unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: w,
            height: h,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: wgpu::CompositeAlphaMode::Opaque,
            color_space: wgpu::SurfaceColorSpace::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);
        let gpu = QuadGpu::new(device.clone(), queue, format);
        Ok(Standalone { surface, config, device, gpu })
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
    }

    /// 渲染一帧并 present。成功返回 0。
    pub fn render_present(&mut self, frame: &GpuFrame) -> i32 {
        if self.config.width != frame.w || self.config.height != frame.h {
            self.config.width = frame.w;
            self.config.height = frame.h;
            self.surface.configure(&self.device, &self.config);
        }
        let f = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => { eprintln!("[gx-gpu] get_current_texture: {other:?}"); return 1; }
        };
        let view = f.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        // screen uniform 必须在 begin_render_pass 之前写入：pass 内写入当前 pass 读不到。
        self.gpu.prepare_screen(frame);
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gx-standalone"),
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
            self.gpu.draw(&mut pass, frame);
        }
        self.gpu.queue.submit(Some(enc.finish()));
        self.gpu.queue.present(f); // wgpu 30：显式 present，Drop 只会 discard
        0
    }
}

/// GPU 离屏渲染端（GX Offscreen 的 GPU 模式）。
///
/// 与 Standalone 的区别：不需要任何原生窗口句柄——adapter 无 compatible_surface
/// 请求，目标是一张离屏 texture（RENDER_ATTACHMENT | COPY_SRC），渲染后经
/// copy_texture_to_buffer + map_async 读回 RGBA 像素。走的是**真实 wgpu + WGSL
/// 管线**（与桌面 Standalone 同一套 QuadGpu::draw），不是 CPU 软光栅冒充。
///
/// 无 GPU adapter 的环境（如未装 lavapipe 的 CI）new() 返回 Err，由 C ABI
/// 明确上报，不静默回退 CPU——CPU 通过不代表 GPU 正确。
pub struct Offscreen {
    gpu: QuadGpu,
    texture: wgpu::Texture,
    w: u32,
    h: u32,
    format: wgpu::TextureFormat,
    /// 上一帧读回的像素（BGRA/RGBA 视 format），供 C ABI 取回。
    last: Vec<u8>,
}

impl Offscreen {
    /// 创建无窗口 GPU 离屏端（默认 Rgba8Unorm，readback 直接是 RGBA8888）。
    pub fn new(w: u32, h: u32) -> Result<Self, String> {
        Self::new_with_format(w, h, wgpu::TextureFormat::Rgba8Unorm)
    }

    /// 指定目标格式的构造。Rust 桌面后端用 Bgra8Unorm（与 surface 同口径），
    /// readback 时会做 BGR→RGB 转换，保证 Go 侧拿到统一 RGBA8888。
    pub fn new_with_format(w: u32, h: u32, format: wgpu::TextureFormat) -> Result<Self, String> {
        let w = w.max(1);
        let h = h.max(1);
        let instance = wgpu::Instance::new(gx_gpu_backend_env_override());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|e| format!("request_adapter(no surface): {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&gx_device_descriptor()))
            .map_err(|e| format!("request_device: {e}"))?;
        let gpu = QuadGpu::new(device.clone(), queue, format);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gx-offscreen-target"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Ok(Offscreen { gpu, texture, w, h, format, last: Vec::new() })
    }

    /// 尺寸变化：重建离屏 texture。
    pub fn resize(&mut self, w: u32, h: u32) {
        let w = w.max(1);
        let h = h.max(1);
        if w == self.w && h == self.h {
            return;
        }
        self.w = w;
        self.h = h;
        self.texture = self.gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gx-offscreen-target"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
    }

    /// 渲染一帧到离屏 texture（真实 GPU 绘制链路）。成功返回 0。
    pub fn render(&mut self, frame: &GpuFrame) -> i32 {
        self.resize(frame.w, frame.h);
        let view = self.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        // screen uniform 必须在 begin_render_pass 之前写入：pass 内写入当前 pass 读不到。
        self.gpu.prepare_screen(frame);
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gx-offscreen"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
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
            self.gpu.draw(&mut pass, frame);
        }
        self.gpu.queue.submit(Some(enc.finish()));
        0
    }

    /// 从离屏 texture 读回 RGBA8888 像素。成功返回 0；无帧返回 3。
    pub fn read_rgba(&mut self) -> Result<&[u8], String> {
        let bytes_per_row = self.w * 4;
        // wgpu 要求 copy_texture_to_buffer 的 bytes_per_row 按 256 对齐。
        let padded = (bytes_per_row + 255) / 256 * 256;
        let buf = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gx-offscreen-readback"),
            size: (padded * self.h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self.gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(self.h),
                },
            },
            wgpu::Extent3d { width: self.w, height: self.h, depth_or_array_layers: 1 },
        );
        self.gpu.queue.submit(Some(enc.finish()));
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        let mapped = slice.get_mapped_range().expect("buffer map");
        self.last.clear();
        self.last.reserve(bytes_per_row as usize * self.h as usize);
        let bgra = matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        for y in 0..self.h as usize {
            let row = &mapped[y * padded as usize..y * padded as usize + bytes_per_row as usize];
            if bgra {
                for px in row.chunks_exact(4) {
                    self.last.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                }
            } else {
                self.last.extend_from_slice(row);
            }
        }
        drop(mapped);
        buf.unmap();
        Ok(&self.last)
    }
}

/// 按平台把 (display_ptr, window_ptr) 翻译成 raw-window-handle 0.6 句柄。
#[allow(unused_variables)]
fn platform_handles(display_ptr: usize, window_ptr: usize) -> Result<(RawDisplayHandle, RawWindowHandle), String> {
    #[cfg(target_os = "linux")]
    {
        use raw_window_handle::{XlibDisplayHandle, XlibWindowHandle};
        let display = std::ptr::NonNull::new(display_ptr as *mut std::ffi::c_void)
            .ok_or("null X11 Display*")?;
        let wh = XlibWindowHandle::new(window_ptr as std::os::raw::c_ulong);
        let dh = XlibDisplayHandle::new(Some(display), 0);
        Ok((RawDisplayHandle::Xlib(dh), RawWindowHandle::Xlib(wh)))
    }
    #[cfg(target_os = "android")]
    {
        use raw_window_handle::{AndroidDisplayHandle, AndroidNdkWindowHandle};
        let win = std::ptr::NonNull::new(window_ptr as *mut std::ffi::c_void)
            .ok_or("null ANativeWindow*")?;
        let wh = AndroidNdkWindowHandle::new(win);
        let dh = RawDisplayHandle::Android(AndroidDisplayHandle::new());
        Ok((dh, RawWindowHandle::AndroidNdk(wh)))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        Err("platform surface handles not wired yet (macOS/Windows: follow-up)".into())
    }
}

/// quad instanced 顶点布局：4 个 Float32x4 属性（64B/实例）。quad 路径不改。
fn inst_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: (INST_FLOATS * 4) as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 32, shader_location: 2 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 48, shader_location: 3 },
        ],
    }
}

/// tex/glyph instanced 顶点布局：前 4 个 vec4 与 [`inst_layout`] 逐字节一致，
/// 追加第 5 个 vec4 = tint RGBA（shader_location 4）。glyph 与图片共用本管线。
fn tex_inst_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: (TEX_INST_FLOATS * 4) as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 32, shader_location: 2 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 48, shader_location: 3 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 64, shader_location: 4 }, // tint
        ],
    }
}

fn empty_buffer(device: &wgpu::Device, bytes: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gx-inst"),
        size: bytes.max(1) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn bytes_of(v: &[f32]) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, v.len() * 4) }
}

fn same_clip(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4
        && (a[2] - b[2]).abs() < 1e-4 && (a[3] - b[3]).abs() < 1e-4
}

/// 完全越界剔除（与 CPU 后端口径一致）。
fn cull(r: [f32; 4], w: f32, h: f32) -> bool {
    r[2] <= 0.0 || r[3] <= 0.0 || r[0] >= w || r[1] >= h || r[0] + r[2] <= 0.0 || r[1] + r[3] <= 0.0
}

fn set_scissor(pass: &mut wgpu::RenderPass<'_>, clip: [f32; 4], w: u32, h: u32) {
    // clip w<=0 → 无裁剪（整屏 scissor）。
    let (x, y, cw, ch) = if clip[2] <= 0.0 || clip[3] <= 0.0 {
        (0.0, 0.0, w as f32, h as f32)
    } else {
        (clip[0], clip[1], clip[2], clip[3])
    };
    let x0 = x.max(0.0).floor() as u32;
    let y0 = y.max(0.0).floor() as u32;
    let x1 = (x + cw).min(w as f32).ceil() as u32;
    let y1 = (y + ch).min(h as f32).ceil() as u32;
    let rw = x1.saturating_sub(x0).min(w - x0);
    let rh = y1.saturating_sub(y0).min(h - y0);
    pass.set_scissor_rect(x0, y0, rw, rh);
}

fn grad_key(g: &Grad) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut s = DefaultHasher::new();
    g.dx.to_bits().hash(&mut s);
    g.dy.to_bits().hash(&mut s);
    for st in &g.stops {
        for v in st {
            v.to_bits().hash(&mut s);
        }
    }
    s.finish()
}

/// 写入渐变 uniform 表。布局：pos_rgb 区 [idx*8+i]*4 = (pos,r,g,b)，
/// alpha 区同偏移 + GRAD_TABLE_FLOATS/2 = (a,0,0,0)。
fn write_grad(table: &mut [f32], idx: usize, g: &Grad) {
    let half = GRAD_TABLE_FLOATS / 2;
    for (i, st) in g.stops.iter().take(MAX_STOPS).enumerate() {
        let o = (idx * MAX_STOPS + i) * 4;
        table[o] = st[0];
        table[o + 1] = st[1];
        table[o + 2] = st[2];
        table[o + 3] = st[3];
        let ao = half + (idx * MAX_STOPS + i) * 4;
        table[ao] = st[4];
    }
}

/// WGSL：quad（SDF 圆角/描边环/渐变）+ tex（UV 采样/圆角遮罩）双管线。
const WGSL: &str = r#"
struct GradTable { pos_rgb: array<vec4f, 512>, alpha: array<vec4f, 512> };
@group(0) @binding(0) var<uniform> grads: GradTable;
// 视口尺寸 (width, height, ·, ·)：像素坐标 → NDC 的除法基准。
@group(0) @binding(1) var<uniform> screen: vec4f;

// 注意：instance 输入只能在 vertex 阶段读取；fragment 需要的字段经插值传递。

struct QuadIn {
  @location(0) rect: vec4f,   // x,y,w,h
  @location(1) color: vec4f,  // rgba 0..255
  @location(2) misc: vec4f,   // radius, border, dirx, diry
  @location(3) grad: vec4f,   // grad_index, stop_count, rotate(deg), ·
};
struct QuadOut {
  @builtin(position) pos: vec4f,
  @location(0) local: vec2f,  // 相对 quad 中心的局部坐标（像素）
  @location(1) half: vec2f,   // 半宽半高
  @location(2) color: vec4f,  // rgba 0..255
  @location(3) misc: vec4f,   // radius, border, dirx, diry
  @location(4) grad: vec4f,   // grad_index, stop_count, ·, ·
};

// 圆角矩形 SDF。pow=2.0 走原 quarter circle 公式（零回归）；
// pow∈(1.01,1.99) 表示 Apple continuous corner（三端统一传 1.38 作为开关哨兵）。
//
// 重要：1.38 只是「是否 continuous」的标记，绝非 superellipse 指数！
// L^p 范数里 p=1 是菱形(切角)、p=2 是圆弧、p>2 才逐渐饱满成 squircle。
// 旧实现直接把哨兵 1.38 当指数代入 → p<2 → 角部往切角方向收缩 → 小按钮上
// 顶边出现平直段、四角像被切掉（八边形观感）。CPU/Skia 端用 cubic k=0.65
// 的饱满连续圆角，数学拟合其 superellipse 指数约为 2.3。这里用同一指数让
// GPU 与 CPU/Skia 三端形状一致。
const CONTINUOUS_EXP: f32 = 2.3;
fn sd_round_rect(p: vec2f, half: vec2f, r: f32, pexp: f32) -> f32 {
  let rr = clamp(r, 0.0, min(half.x, half.y));
  let q = abs(p) - half + vec2f(rr);
  if (pexp <= 1.01 || pexp >= 1.99) {
    return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - rr;
  }
  // 仅角部（q 两分量都为正）替换为 superellipse 距离；边部保持原公式，
  // 保证直边覆盖率不变。superellipse: (|x|^n + |y|^n)^(1/n)，n=CONTINUOUS_EXP。
  let m = max(q, vec2f(0.0));
  let inv = 1.0 / CONTINUOUS_EXP;
  let d = pow(pow(m.x / max(rr, 0.001), CONTINUOUS_EXP) + pow(m.y / max(rr, 0.001), CONTINUOUS_EXP), inv) * rr;
  return d + min(max(q.x, q.y), 0.0) - rr;
}
fn cov(d: f32) -> f32 { return clamp(0.5 - d, 0.0, 1.0); }

// 描边环的角度扇区裁剪（CSS 单边边框圆角语义）。local 相对盒中心，屏幕 y 向下，
// atan2(local.y, local.x) ∈ [-180,180]。arc=[start,end]；[0,0]=整圈不裁剪（零回归）。
// end<start 表示跨越 ±180 分界（如左边框 [135,-135]）。
fn arc_mask(local: vec2f, arc: vec2f) -> f32 {
  if (arc.x == 0.0 && arc.y == 0.0) { return 1.0; }
  let deg = degrees(atan2(local.y, local.x));
  // 半开区间 [start,end)：四扇区在边界恰好 tile，避免相邻边框色在 1px 处重叠。
  if (arc.x <= arc.y) {
    return select(0.0, 1.0, deg >= arc.x && deg < arc.y);
  }
  return select(0.0, 1.0, deg >= arc.x || deg < arc.y);
}

// 4× 超采样圆角覆盖率：在像素内 2×2 子采样点（±0.25px）分别求覆盖率再平均。
// 单点像素中心采样在斜边/弧线上过渡带过窄（约 1px），放大后呈明显台阶（"毛刺"）；
// 子采样把过渡带扩展到约 2.4×、灰阶更细腻，边缘更顺滑（见数值模拟：过渡像素
// 396→940、灰阶 42→51）。
// 快速路径：像素中心远离所有覆盖率过渡带时 4 个子采样结果一致，直接返回，
// 只有边缘带 ~1px 宽走 4× SDF，绝大多数像素仍是单采样，性能可控。
fn cov_ss(local: vec2f, half: vec2f, r: f32, pexp: f32, bw: f32) -> f32 {
  let dc = sd_round_rect(local, half, r, pexp);
  if (bw <= 0.0) {
    if (dc > 1.0) { return 0.0; }
    if (dc < -1.0) { return 1.0; }
  } else {
    let dc2 = dc + bw;
    if (dc > 1.0 && dc2 > 1.0) { return 0.0; }
    if (dc < -1.0 && dc2 < -1.0) { return 0.0; }
  }
  let o = 0.25;
  let d1 = sd_round_rect(local + vec2f(-o, -o), half, r, pexp);
  let d2 = sd_round_rect(local + vec2f( o, -o), half, r, pexp);
  let d3 = sd_round_rect(local + vec2f(-o,  o), half, r, pexp);
  let d4 = sd_round_rect(local + vec2f( o,  o), half, r, pexp);
  if (bw <= 0.0) {
    return (cov(d1) + cov(d2) + cov(d3) + cov(d4)) * 0.25;
  }
  // 内侧描边环（CSS border）：每子点算 cov(d)-cov(d+bw) 再平均。
  let s1 = clamp(cov(d1) - cov(d1 + bw), 0.0, 1.0);
  let s2 = clamp(cov(d2) - cov(d2 + bw), 0.0, 1.0);
  let s3 = clamp(cov(d3) - cov(d3 + bw), 0.0, 1.0);
  let s4 = clamp(cov(d4) - cov(d4 + bw), 0.0, 1.0);
  return (s1 + s2 + s3 + s4) * 0.25;
}

// 绕盒子中心旋转相对偏移（CSS transform-origin 默认 50% 50%）。
// 屏幕 y 向下，正角度顺时针：标准二维旋转矩阵。
fn rot_center(rel: vec2f, deg: f32) -> vec2f {
  if (deg == 0.0) { return rel; }
  let a = radians(deg);
  let cs = cos(a);
  let sn = sin(a);
  return vec2f(rel.x * cs - rel.y * sn, rel.x * sn + rel.y * cs);
}

@vertex fn quad_vs(@builtin(vertex_index) vi: u32, q: QuadIn) -> QuadOut {
  var c = array<vec2f,6>(
    vec2f(0.0,0.0), vec2f(1.0,0.0), vec2f(1.0,1.0),
    vec2f(0.0,0.0), vec2f(1.0,1.0), vec2f(0.0,1.0));
  let k = c[vi];
  var o: QuadOut;
  // transform:rotate：顶点绕盒中心旋转；local 保持未旋转，SDF 圆角随顶点
  // 映射自然旋转（在旋转后的四边形内部仍是同一个圆角矩形）。
  let rel = rot_center((k - vec2f(0.5, 0.5)) * q.rect.zw, q.grad.z);
  let px = q.rect.xy + q.rect.zw * 0.5 + rel;
  // 像素坐标 → NDC（y 轴翻转：屏幕 y 向下，NDC y 向上）。
  let ndc = (px / max(screen.xy, vec2f(1.0))) * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0);
  o.pos = vec4f(ndc, 0.0, 1.0);
  o.local = (k - vec2f(0.5, 0.5)) * q.rect.zw;
  o.half = q.rect.zw * 0.5;
  o.color = q.color;
  o.misc = q.misc;
  o.grad = q.grad;
  return o;
}

@fragment fn quad_fs(in: QuadOut) -> @location(0) vec4f {
  // 4× 超采样覆盖率（含内侧描边环语义）。内侧环使直边与圆角覆盖率一致、
  // 弧线均匀；超采样进一步消除斜边/弧线上的台阶毛刺。
  var a = cov_ss(in.local, in.half, in.misc.x, in.grad.w, in.misc.y);
  var rgb = in.color.rgb / 255.0;
  // 描边环（misc.y>0）时 misc.zw 携带 arc 扇区；填充/渐变时为 dir。
  // 仅对描边环施加角度裁剪，让 border-top-color 单边沿圆角画成弧（CSS spinner 语义）。
  if (in.misc.y > 0.0) {
    a = a * arc_mask(in.local, vec2f(in.misc.z, in.misc.w));
  }
  var alpha = (in.color.a / 255.0) * a;
  let dir = vec2f(in.misc.z, in.misc.w);
  if (in.misc.y <= 0.0 && (dir.x != 0.0 || dir.y != 0.0)) {
    // 线性渐变：方向单位向量 + 投影渐变线（CSS 语义，与 Go/Skia 端同算法）。
    let nd = normalize(dir);
    // 渐变线长度 = 盒子在渐变方向上的投影全长，与 Go gradientAxisLen 同口径：
    //   L = |dx| * (2*half.x) + |dy| * (2*half.y)
    // local 是相对中心的坐标（范围 ±half），故 t = dot(local,nd)/L + 0.5。
    // 旧实现多乘了 0.5，导致渐变只走一半就到终点色：90deg/120px 的盒子里
    // x=30(25% 位置)被算成 t=0（纯红），浏览器正确值应为 25% 插值。(255,0,0) vs (190,0,64)
    let len = in.half.x * 2.0 * abs(nd.x) + in.half.y * 2.0 * abs(nd.y);
    let t = clamp(dot(in.local, nd) / max(len, 1e-6) + 0.5, 0.0, 1.0);
    let gi = u32(in.grad.x);
    let n = clamp(u32(in.grad.y), 1u, 8u);
    var col = grads.pos_rgb[gi * 8u].yzw;
    var ca = grads.alpha[gi * 8u].x;
    for (var i = 1u; i < 8u; i = i + 1u) {
      if (i >= n) { break; }
      let cur = grads.pos_rgb[gi * 8u + i];
      let cura = grads.alpha[gi * 8u + i].x;
      let pre = grads.pos_rgb[gi * 8u + i - 1u];
      let prea = grads.alpha[gi * 8u + i - 1u].x;
      let span = max(cur.x - pre.x, 1e-6);
      let f = clamp((t - pre.x) / span, 0.0, 1.0);
      col = mix(col, cur.yzw, f);
      ca = mix(ca, cura, f);
    }
    rgb = col / 255.0;
    alpha = (ca / 255.0) * a;
  }
  return vec4f(rgb * alpha, alpha); // 预乘输出
}

struct TexIn {
  @location(0) rect: vec4f,
  @location(1) uv: vec4f,     // u0,v0,u1,v1（像素）
  @location(2) misc: vec4f,   // radius, alpha, tex_w, tex_h
  @location(3) flags: vec4f,  // premul(1/0), rotate(deg), corner_pow, kind(0=tex,1=mask,2=color)
  @location(4) tint: vec4f,   // RGBA 0..255：字形染色色（普通纹理填不透明白）
};
struct TexOut {
  @builtin(position) pos: vec4f,
  @location(0) local: vec2f,
  @location(1) half: vec2f,
  @location(2) uv: vec2f,
  @location(3) misc: vec4f,   // radius, alpha, tex_w, tex_h
  @location(4) flags: vec4f,  // premul(1/0), ·, corner_pow, kind
  @location(5) tint: vec4f,   // RGBA 0..255
};

@vertex fn tex_vs(@builtin(vertex_index) vi: u32, t: TexIn) -> TexOut {
  var c = array<vec2f,6>(
    vec2f(0.0,0.0), vec2f(1.0,0.0), vec2f(1.0,1.0),
    vec2f(0.0,0.0), vec2f(1.0,1.0), vec2f(0.0,1.0));
  let k = c[vi];
  var o: TexOut;
  let rel = rot_center((k - vec2f(0.5, 0.5)) * t.rect.zw, t.flags.y);
  let px = t.rect.xy + t.rect.zw * 0.5 + rel;
  let ndc = (px / max(screen_tex.xy, vec2f(1.0))) * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0);
  o.pos = vec4f(ndc, 0.0, 1.0);
  o.local = (k - vec2f(0.5, 0.5)) * t.rect.zw;
  o.half = t.rect.zw * 0.5;
  o.uv = vec2f(mix(t.uv.x, t.uv.z, k.x), mix(t.uv.y, t.uv.w, k.y));
  o.misc = t.misc;
  o.flags = t.flags;
  o.tint = t.tint;
  return o;
}

@group(0) @binding(0) var tex_src: texture_2d<f32>;
@group(0) @binding(1) var tex_smp: sampler;
@group(0) @binding(2) var<uniform> screen_tex: vec4f;

@fragment fn tex_fs(in: TexOut) -> @location(0) vec4f {
  let mask = cov_ss(in.local, in.half, in.misc.x, in.flags.z, 0.0);
  let uv = in.uv / vec2f(max(in.misc.z, 1.0), max(in.misc.w, 1.0));
  let c = textureSample(tex_src, tex_smp, uv);
  let opacity = in.misc.y;
  let kind = in.flags.w;
  var rgb: vec3f;
  var a: f32;
  if (kind < 0.5) {
    // 普通纹理：与 glyph 化之前逐字节一致（零回归）。
    rgb = c.rgb;
    a = c.a;
    if (in.flags.x < 0.5) { rgb = rgb * a; } // 直通 alpha 数据 → 预乘
    rgb = rgb * opacity;
    a = a * opacity;
  } else if (kind < 1.5) {
    // Mask 字形：atlas 的 A 通道存直通 coverage（premul=false），rgb 无意义。
    // 用 tint 染色，输出预乘：rgb=tint.rgb×a，a=tint.a×coverage×opacity。
    // 这正是 glyphon mask 口径 vec4(color.rgb, color.a*coverage.r) 的预乘形式。
    let cov = c.a;
    let tint_a = in.tint.a / 255.0;
    a = tint_a * cov * opacity;
    rgb = (in.tint.rgb / 255.0) * a;
  } else {
    // Color 字形（彩色 emoji）：保留 atlas 栅格色，tint.a 作额外调制（默认 255=不调制）。
    // atlas 直通 alpha 时先转预乘，再乘调制与整体透明度；输出仍为预乘。
    rgb = c.rgb;
    a = c.a;
    if (in.flags.x < 0.5) { rgb = rgb * a; }
    let mod_a = in.tint.a / 255.0;
    rgb = rgb * mod_a * opacity;
    a = a * mod_a * opacity;
  }
  return vec4f(rgb * mask, a * mask);
}
"#;

// ---------- GPU 后端单测（llvmpipe/lavapipe 可跑，无窗口依赖） ----------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TexUpload;

    async fn device_or_skip() -> Option<(wgpu::Device, wgpu::Queue)> {
        let instance = wgpu::Instance::new(gx_gpu_backend_env_override());
        let Ok(adapter) = instance.request_adapter(&wgpu::RequestAdapterOptions::default()).await else {
            eprintln!("[gx_gpu test] no GPU adapter, skip offscreen test");
            return None;
        };
        let Ok((device, queue)) = adapter.request_device(&gx_device_descriptor()).await else {
            return None;
        };
        Some((device, queue))
    }

    /// 原型（glyphon 替换可行性）：验证一个字形纹理 quad（Prim::Tex）能与普通
    /// Prim::Quad 在同一 GpuFrame / 同一 draw_range 中按文档序交错绘制，并各自
    /// 携带 clip / alpha / transform:rotate。这是「文字成为统一管线普通绘制指令」
    /// 的最小像素级证明——字形纹理来自任意 atlas（此处用纯白模拟字形掩码），
    /// 完全不依赖 glyphon 的独立 pipeline / TextRenderer / prepare-render 旁路。
    #[test]
    fn glyph_tex_interleaves_with_quad_in_one_pass() {
        let Ok(mut off) = Offscreen::new(128, 32) else {
            eprintln!("[gx_gpu test] no GPU adapter, skip glyph interleaving prototype");
            return;
        };
        let mut f = GpuFrame::new(128, 32, [0.0, 0.0, 0.0, 255.0]);
        // 假字形 atlas：16×16 全白不透明，premul=true（模拟已预乘的字形掩码）。
        f.uploads.push(TexUpload {
            id: 1,
            key: 1,
            w: 16,
            h: 16,
            data: std::sync::Arc::new(vec![255u8; 16 * 16 * 4]),
            premul: true,
        });
        let uv_full = [0.0, 0.0, 16.0, 16.0];
        let no_clip = [0.0, 0.0, 0.0, 0.0];

        // 区域0 [0..32]：Quad → Tex → Quad 三段交错（核心命题）。
        f.quad([0.0, 0.0, 32.0, 32.0], no_clip, [255.0, 0.0, 0.0, 255.0], 0.0, 0.0); // 红底
        f.tex([8.0, 4.0, 16.0, 24.0], no_clip, 1, uv_full, 0.0, 1.0); // 白字形覆盖红
        f.quad([12.0, 10.0, 8.0, 12.0], no_clip, [0.0, 0.0, 255.0, 255.0], 0.0, 0.0); // 蓝覆盖字形
        // 区域1 [32..64]：Tex 带 clip（祖先 overflow 裁剪），clip 只放行左半。
        f.tex([32.0, 0.0, 32.0, 32.0], [32.0, 0.0, 16.0, 32.0], 1, uv_full, 0.0, 1.0);
        // 区域2 [64..96]：Tex 带 alpha=0.5（整体透明度）。
        f.tex([64.0, 0.0, 32.0, 32.0], no_clip, 1, uv_full, 0.0, 0.5);
        // 区域3 [96..128]：Tex 带 transform:rotate=90°（绕盒中心）。
        f.pending_rotate = 90.0;
        f.tex([100.0, 12.0, 24.0, 8.0], no_clip, 1, uv_full, 0.0, 1.0);
        f.pending_rotate = 0.0;

        assert_eq!(off.render(&f), 0);
        let px = off.read_rgba().expect("readback failed").to_vec();
        assert_eq!(px.len(), 128 * 32 * 4, "readback 尺寸应为 128x32 RGBA");
        let at = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 128 + x) * 4;
            [px[o], px[o + 1], px[o + 2], px[o + 3]]
        };

        // 区域0：三段交错的覆盖顺序（后画覆盖先画）。
        let red = at(4, 16); // 仅红底
        let white = at(10, 16); // Q1→T1：字形覆盖红底
        let blue = at(16, 16); // Q1→T1→Q2：蓝覆盖字形
        assert!(red[0] > 200 && red[1] < 60 && red[2] < 60, "交错区底层应为红: {:?}", red);
        assert!(white[0] > 200 && white[1] > 200 && white[2] > 200, "字形 Tex 应覆盖红 Quad: {:?}", white);
        assert!(blue[2] > 200 && blue[0] < 60 && blue[1] < 60, "第二 Quad 应覆盖字形 Tex: {:?}", blue);

        // 区域1：clip 裁剪。
        let in_clip = at(40, 16);
        let out_clip = at(56, 16);
        assert!(in_clip[0] > 200, "clip 内应为白: {:?}", in_clip);
        assert!(out_clip[0] < 60, "clip 外应为清屏黑: {:?}", out_clip);

        // 区域2：alpha=0.5 混合。
        let half = at(80, 16);
        assert!(half[0] > 90 && half[0] < 170, "alpha=0.5 白叠黑应约 128: {:?}", half);

        // 区域3：rotate=90°——中心仍白，原长条内、旋转后应空出的点变黑。
        let rot_center_px = at(112, 16);
        let rot_out = at(104, 16);
        assert!(rot_center_px[0] > 200, "旋转后中心应仍为白: {:?}", rot_center_px);
        assert!(rot_out[0] < 60, "旋转后空出点应为黑: {:?}", rot_out);

        // 探针：打印全部采样点，便于口径偏差时定位。
        eprintln!("[glyph-proto] red={:?} white={:?} blue={:?} in_clip={:?} out_clip={:?} half={:?} rot_c={:?} rot_out={:?}",
            red, white, blue, in_clip, out_clip, half, rot_center_px, rot_out);
    }

    /// 诊断（coverage 语义，回应用户问题 1）：把字形当作灰度 coverage 贴图
    /// （RGB=255, A=coverage 阶梯）喂给现有 tex_pipeline，验证：
    ///  1) coverage 阶梯能被正确采样并混合（premul=true，A 直接作为覆盖率）；
    ///  2) 输出颜色恒为白——证明现有管线**无法给字形染色**（无 tint 字段），
    ///     即 glyphon 替换时必须新增 tint 通路，不能只靠 Prim::Tex 现状。
    /// 本测试只诊断现状、不改生产 shader；染色方案见评审报告。
    #[test]
    fn glyph_coverage_atlas_semantics_diagnostic() {
        let Ok(mut off) = Offscreen::new(64, 16) else {
            eprintln!("[gx_gpu test] no GPU adapter, skip coverage diagnostic");
            return;
        };
        // 32×8 纹理，4 个 8×8 字形槽横排：A 覆盖率 = 0/64/128/255，RGB 全 255。
        // premul=false：shader 会 rgb*=a，把 coverage 同时应用到 RGB 和 A（合法预乘输出）。
        let covs = [0u8, 64, 128, 255];
        let mut data = Vec::with_capacity(32 * 8 * 4);
        for _y in 0..8 {
            for slot in 0..4 {
                for _x in 0..8 {
                    data.extend_from_slice(&[255, 255, 255, covs[slot]]);
                }
            }
        }
        let mut f = GpuFrame::new(64, 16, [0.0, 0.0, 0.0, 255.0]);
        f.uploads.push(TexUpload {
            id: 1, key: 1, w: 32, h: 8,
            data: std::sync::Arc::new(data), premul: false,
        });
        for i in 0..4 {
            let x = (i * 16) as f32;
            // uv 窗口严格覆盖单个槽 [8i,0 .. 8i+8,8]，中心采样点落在槽内。
            let u0 = (i * 8) as f32;
            f.tex([x, 0.0, 16.0, 16.0], [0.0, 0.0, 0.0, 0.0], 1,
                [u0, 0.0, u0 + 8.0, 8.0], 0.0, 1.0);
        }
        assert_eq!(off.render(&f), 0);
        let px = off.read_rgba().expect("readback failed").to_vec();
        let at = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [px[o], px[o + 1], px[o + 2], px[o + 3]]
        };
        let c0 = at(8, 8);   // coverage=0   → 应透明（黑）
        let c64 = at(24, 8); // coverage=64  → 约 25% 白
        let c128 = at(40, 8); // coverage=128 → 约 50% 白
        let c255 = at(56, 8); // coverage=255 → 全白
        // 1) coverage 阶梯混合正确（亮度随覆盖率单调上升）。
        assert!(c0[0] < 40, "coverage=0 应近黑: {:?}", c0);
        assert!(c64[0] > 40 && c64[0] < 100, "coverage=64 应约 64: {:?}", c64);
        assert!(c128[0] > 100 && c128[0] < 170, "coverage=128 应约 128: {:?}", c128);
        assert!(c255[0] > 220, "coverage=255 应近白: {:?}", c255);
        // 2) 输出恒为灰/白（R≈G≈B）——证明无 tint，无法染色成彩色字形。
        assert!((c128[0] as i32 - c128[1] as i32).abs() < 12
             && (c128[1] as i32 - c128[2] as i32).abs() < 12,
            "coverage 字形输出应无色偏（R≈G≈B，即无法 tint）: {:?}", c128);
        eprintln!("[coverage-diag] cov0={:?} cov64={:?} cov128={:?} cov255={:?}", c0, c64, c128, c255);
    }

    /// 构造假字形 atlas：一张 32×16 纹理，3 个 8×16 槽横排：
    ///   slot0 (u 0..8)  = coverage=255（实心 mask）
    ///   slot1 (u 8..16) = coverage=128（半透明 mask，直通 alpha）
    ///   slot2 (u 16..24)= 彩色 emoji：RGB=(40,180,90), A=255（栅格色，直通）
    ///   slot3 (u 24..32)= coverage=0（全空 mask）
    /// premul=false（与 glyphon SwashCache mask 口径一致，shader 侧按直通处理）。
    fn fake_glyph_atlas() -> TexUpload {
        let mut data = Vec::with_capacity(32 * 16 * 4);
        for _y in 0..16 {
            for slot in 0..4 {
                for _x in 0..8 {
                    let px = match slot {
                        0 => [255, 255, 255, 255],  // 实心
                        1 => [255, 255, 255, 128],  // 半透明 coverage
                        2 => [40, 180, 90, 255],    // 彩色 emoji
                        _ => [255, 255, 255, 0],    // 全空
                    };
                    data.extend_from_slice(&px);
                }
            }
        }
        TexUpload { id: 1, key: 1, w: 32, h: 16, data: std::sync::Arc::new(data), premul: false }
    }

    /// 阶段 B.1 核心命题：Prim::Glyph 语义独立、执行复用 tex 管线，与 Quad/Tex
    /// 按 PaintCommand 顺序**交错合批**（不分组、不旁路）。一帧内按序 push：
    ///   Quad(红底) → Glyph(Mask 白) → Quad(蓝覆盖) → Glyph(Mask 红) → Tex(图片) → Glyph
    /// 逐像素断言后画覆盖先画，证明字形进入统一序列、无 glyphon 式独立 render 旁路。
    #[test]
    fn prim_glyph_interleaves_with_quad_and_tex_in_one_pass() {
        let Ok(mut off) = Offscreen::new(128, 32) else {
            eprintln!("[gx_gpu test] no GPU adapter, skip glyph interleave test");
            return;
        };
        let mut f = GpuFrame::new(128, 32, [0.0, 0.0, 0.0, 255.0]);
        f.uploads.push(fake_glyph_atlas());
        // 图片纹理 id=2：纯青色，用于验证 Glyph 与 Tex 交错。
        let mut cyan = Vec::with_capacity(8 * 8 * 4);
        for _ in 0..(8 * 8) {
            cyan.extend_from_slice(&[0u8, 200, 200, 255]);
        }
        f.uploads.push(TexUpload {
            id: 2, key: 2, w: 8, h: 8,
            data: std::sync::Arc::new(cyan),
            premul: true,
        });
        let no_clip = [0.0, 0.0, 0.0, 0.0];
        let slot = |u: f32| [u, 0.0, u + 8.0, 16.0];

        // 区域0 [0..32]：Quad→Glyph→Quad 三段交错（核心）。
        f.quad([0.0, 0.0, 32.0, 32.0], no_clip, [255.0, 0.0, 0.0, 255.0], 0.0, 0.0); // 红底
        f.glyph([8.0, 4.0, 16.0, 24.0], no_clip, 1, slot(0.0),
            [255.0, 255.0, 255.0, 255.0], 1.0, crate::GlyphKind::Mask); // 白字覆盖红
        f.quad([12.0, 10.0, 8.0, 12.0], no_clip, [0.0, 0.0, 255.0, 255.0], 0.0, 0.0); // 蓝覆盖字
        // 区域1 [32..64]：Glyph(Mask 红 tint) → Tex(青图片) → Glyph(Mask 白)
        // 验证 Glyph 与 Tex 的交错（不是「所有字形一批、所有图片一批」）。
        f.glyph([32.0, 0.0, 16.0, 32.0], no_clip, 1, slot(0.0),
            [255.0, 0.0, 0.0, 255.0], 1.0, crate::GlyphKind::Mask);
        f.tex([48.0, 0.0, 16.0, 32.0], no_clip, 2, [0.0, 0.0, 8.0, 8.0], 0.0, 1.0);
        f.glyph([56.0, 8.0, 8.0, 16.0], no_clip, 1, slot(0.0),
            [255.0, 255.0, 255.0, 255.0], 1.0, crate::GlyphKind::Mask);

        assert_eq!(off.render(&f), 0);
        let px = off.read_rgba().expect("readback failed").to_vec();
        let at = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 128 + x) * 4;
            [px[o], px[o + 1], px[o + 2], px[o + 3]]
        };
        // 区域0：三段交错覆盖顺序。
        let red = at(4, 16);    // 仅红底
        let white = at(10, 16); // Q→G：白字覆盖红
        let blue = at(16, 16);  // Q→G→Q：蓝覆盖白字
        assert!(red[0] > 200 && red[1] < 60 && red[2] < 60, "底层应红: {:?}", red);
        assert!(white[0] > 200 && white[1] > 200 && white[2] > 200, "Mask 白字应覆盖红 Quad: {:?}", white);
        assert!(blue[2] > 200 && blue[0] < 60 && blue[1] < 60, "第二 Quad 应覆盖字形: {:?}", blue);
        // 区域1：Glyph(Mask 红) → Tex(青) → Glyph(Mask 白) 交错。
        let red_glyph = at(36, 16); // 红 tint 字形
        let cyan_tex = at(52, 16);  // 青图片覆盖部分
        let white_glyph = at(60, 16); // 白字形覆盖青图片
        assert!(red_glyph[0] > 200 && red_glyph[1] < 60, "Mask 红 tint 应染成红: {:?}", red_glyph);
        assert!(cyan_tex[1] > 150 && cyan_tex[2] > 150 && cyan_tex[0] < 60, "Tex 青图片: {:?}", cyan_tex);
        assert!(white_glyph[0] > 200 && white_glyph[1] > 200, "后续 Glyph 应覆盖 Tex: {:?}", white_glyph);
        eprintln!("[glyph-interleave] red={:?} white={:?} blue={:?} red_g={:?} cyan={:?} white_g={:?}",
            red, white, blue, red_glyph, cyan_tex, white_glyph);
    }

    /// 阶段 B.1：Mask/Color 两种字形语义 + tint + coverage + premul 正确性。
    /// 4 个横排区域：Mask 实心红 tint / Mask coverage=128 蓝 tint / Color 彩色 emoji /
    /// Mask alpha=0.5 白字（整体透明度）。逐像素验证染色、保色、覆盖率、premul。
    #[test]
    fn prim_glyph_mask_color_tint_and_coverage() {
        let Ok(mut off) = Offscreen::new(128, 32) else {
            eprintln!("[gx_gpu test] no GPU adapter, skip glyph tint/color test");
            return;
        };
        let mut f = GpuFrame::new(128, 32, [0.0, 0.0, 0.0, 255.0]);
        f.uploads.push(fake_glyph_atlas());
        let no_clip = [0.0, 0.0, 0.0, 0.0];
        // 区域0：Mask 实心 + 红 tint → 应为红（证明 coverage×tint 染色通路生效）。
        f.glyph([0.0, 0.0, 32.0, 32.0], no_clip, 1, [0.0, 0.0, 8.0, 16.0],
            [255.0, 0.0, 0.0, 255.0], 1.0, crate::GlyphKind::Mask);
        // 区域1：Mask coverage=128 + 蓝 tint → 蓝半透明（128/255 覆盖率）。
        f.glyph([32.0, 0.0, 32.0, 32.0], no_clip, 1, [8.0, 0.0, 16.0, 16.0],
            [0.0, 0.0, 255.0, 255.0], 1.0, crate::GlyphKind::Mask);
        // 区域2：Color 彩色 emoji（RGB=40,180,90）→ 保留栅格色，不被 tint 改色。
        f.glyph([64.0, 0.0, 32.0, 32.0], no_clip, 1, [16.0, 0.0, 24.0, 16.0],
            [255.0, 255.0, 255.0, 255.0], 1.0, crate::GlyphKind::Color);
        // 区域3：Mask 实心 + 白 tint + alpha=0.5 → 半透明白（128 灰）。
        f.glyph([96.0, 0.0, 32.0, 32.0], no_clip, 1, [0.0, 0.0, 8.0, 16.0],
            [255.0, 255.0, 255.0, 255.0], 0.5, crate::GlyphKind::Mask);

        assert_eq!(off.render(&f), 0);
        let px = off.read_rgba().expect("readback failed").to_vec();
        let at = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 128 + x) * 4;
            [px[o], px[o + 1], px[o + 2], px[o + 3]]
        };
        let solid_red = at(16, 16);
        let half_blue = at(48, 16);
        let emoji = at(80, 16);
        let half_white = at(112, 16);
        assert!(solid_red[0] > 220 && solid_red[1] < 40 && solid_red[2] < 40, "Mask 红 tint: {:?}", solid_red);
        assert!(half_blue[2] > 100 && half_blue[2] < 160 && half_blue[0] < 40, "Mask coverage=128 蓝 tint 应半透明: {:?}", half_blue);
        assert!(emoji[1] > 150 && emoji[0] < 90 && emoji[2] > 60 && emoji[2] < 140, "Color emoji 应保留 (40,180,90): {:?}", emoji);
        assert!(half_white[0] > 100 && half_white[0] < 160 && half_white[1] > 100 && half_white[1] < 160,
            "Mask alpha=0.5 应约 128 灰: {:?}", half_white);
        eprintln!("[glyph-tint] solid_red={:?} half_blue={:?} emoji={:?} half_white={:?}",
            solid_red, half_blue, emoji, half_white);
    }

    /// 阶段 B.1：字形与图片共用 tex 管线时，clip / rotate 能力原样复用（无需新管线）。
    #[test]
    fn prim_glyph_reuses_clip_and_rotate() {
        let Ok(mut off) = Offscreen::new(64, 16) else {
            eprintln!("[gx_gpu test] no GPU adapter, skip glyph clip/rotate test");
            return;
        };
        let mut f = GpuFrame::new(64, 16, [0.0, 0.0, 0.0, 255.0]);
        f.uploads.push(fake_glyph_atlas());
        // 区域0 [0..32]：clip 只放行左半，右半应清屏黑。
        f.glyph([0.0, 0.0, 32.0, 16.0], [0.0, 0.0, 16.0, 16.0], 1,
            [0.0, 0.0, 8.0, 16.0], [255.0, 255.0, 255.0, 255.0], 1.0, crate::GlyphKind::Mask);
        // 区域1 [32..64]：rotate=90°，长条旋转后原长条端点空出。
        f.pending_rotate = 90.0;
        f.glyph([36.0, 4.0, 24.0, 8.0], [0.0, 0.0, 0.0, 0.0], 1,
            [0.0, 0.0, 8.0, 16.0], [255.0, 255.0, 255.0, 255.0], 1.0, crate::GlyphKind::Mask);
        f.pending_rotate = 0.0;
        assert_eq!(off.render(&f), 0);
        let px = off.read_rgba().expect("readback failed").to_vec();
        let at = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 64 + x) * 4;
            [px[o], px[o + 1], px[o + 2], px[o + 3]]
        };
        assert!(at(8, 8)[0] > 200, "clip 内应白: {:?}", at(8, 8));
        assert!(at(24, 8)[0] < 60, "clip 外应黑: {:?}", at(24, 8));
        assert!(at(48, 8)[0] > 200, "rotate 后中心应白: {:?}", at(48, 8));
        assert!(at(40, 8)[0] < 60, "rotate 后空出点应黑: {:?}", at(40, 8));
    }

    /// GPU 离屏端（Offscreen）真实渲染 + readback：证明走的是真实 wgpu+WGSL
    /// 管线，读回的像素反映 quad 绘制结果，而不是 CPU 软光栅冒充。
    #[test]
    fn offscreen_readback_reflects_real_gpu_draw() {
        let Ok(mut off) = Offscreen::new(64, 64) else {
            eprintln!("[gx_gpu test] no GPU adapter, skip offscreen readback test");
            return;
        };
        let mut f = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        // 左半屏画红色 quad（像素 8,32 在 quad 内；56,32 在 quad 外应为黑）。
        f.quad([0.0, 0.0, 32.0, 64.0], [0.0, 0.0, 0.0, 0.0], [255.0, 0.0, 0.0, 255.0], 0.0, 0.0);
        assert_eq!(off.render(&f), 0);
        let px = off.read_rgba().expect("readback failed").to_vec();
        assert_eq!(px.len(), 64 * 64 * 4, "readback 尺寸应为 64x64 RGBA");
        let inside = (32 * 64 + 8) * 4;
        let outside = (32 * 64 + 56) * 4;
        assert!(px[inside] > 200 && px[inside + 1] < 60, "quad 内应为红色: {:?}", &px[inside..inside + 4]);
        assert!(px[outside] < 60, "quad 外应为清屏黑: {:?}", &px[outside..outside + 4]);
    }

    /// 90deg 线性渐变的像素级跨度断言（浏览器 golden 抓到的真 bug 回归）。
    ///
    /// 旧实现 GPU 渐变线长度多乘了 0.5，导致渐变被压缩到盒子中间一半：
    /// 64px 宽的红→蓝渐变里 x=16(25%)被算成 t=0（纯红），而 CSS/Go/Skia
    /// 应给出 25% 插值 (≈191,0,64)。此处逐点回读锁定全宽跨度口径。
    #[test]
    fn offscreen_linear_gradient_spans_full_box() {
        let Ok(mut off) = Offscreen::new(64, 32) else {
            eprintln!("[gx_gpu test] no GPU adapter, skip gradient span test");
            return;
        };
        let mut f = GpuFrame::new(64, 32, [0.0, 0.0, 0.0, 255.0]);
        f.gradient(
            [0.0, 0.0, 64.0, 32.0], [0.0, 0.0, 0.0, 0.0], 0.0,
            Grad {
                dx: 1.0, dy: 0.0, // 90deg = 向右
                stops: vec![
                    [0.0, 255.0, 0.0, 0.0, 255.0],
                    [1.0, 0.0, 0.0, 255.0, 255.0],
                ],
            },
        );
        assert_eq!(off.render(&f), 0);
        let px = off.read_rgba().expect("readback failed").to_vec();
        let at = |x: usize| -> [u8; 4] {
            let o = (16 * 64 + x) * 4;
            [px[o], px[o + 1], px[o + 2], px[o + 3]]
        };
        // 若有 4x 超采样边缘影响，取 x=16/32/48 的内部点；y=16 在盒子中部。
        let q = at(16);
        assert!(q[0] > 150 && q[0] < 225 && q[2] > 30 && q[2] < 100,
            "x=16 应为约 25% 插值 (R≈191,B≈64)，实际 {:?}", q);
        let mid = at(32);
        assert!(mid[0] > 95 && mid[0] < 160 && mid[2] > 95 && mid[2] < 160,
            "x=32 应为约 50% 插值 (R≈128,B≈128)，实际 {:?}", mid);
        let q3 = at(48);
        assert!(q3[0] > 30 && q3[0] < 100 && q3[2] > 150 && q3[2] < 225,
            "x=48 应为约 75% 插值 (R≈64,B≈191)，实际 {:?}", q3);
    }

    /// 离屏渲染一帧：验证 WGSL 编译、管线创建与 draw 调用不 panic
    /// （shader 编译错误会在此暴露；像素级语义由 cpu 后端单测覆盖）。
    #[test]
    fn offscreen_draw_compiles_and_runs() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);
        let mut f = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        // 纯色 quad + 渐变 quad + 纹理 quad，覆盖全部三条路径。
        f.quad([0.0, 16.0, 32.0, 32.0], [0.0, 0.0, 0.0, 0.0], [255.0, 0.0, 0.0, 255.0], 4.0, 0.0);
        f.gradient(
            [32.0, 16.0, 32.0, 32.0], [0.0, 0.0, 0.0, 0.0], 0.0,
            Grad { dx: 0.0, dy: -1.0, stops: vec![[0.0, 0.0, 0.0, 0.0, 255.0], [1.0, 255.0, 255.0, 255.0, 255.0]] },
        );
        f.quad([8.0, 8.0, 16.0, 16.0], [0.0, 0.0, 0.0, 0.0], [0.0, 255.0, 0.0, 255.0], 0.0, 2.0);
        f.uploads.push(TexUpload {
            id: 1, key: 1, w: 4, h: 4,
            data: std::sync::Arc::new(vec![255u8; 4 * 4 * 4]),
            premul: true,
        });
        f.tex([16.0, 40.0, 16.0, 16.0], [0.0, 0.0, 0.0, 0.0], 1, [0.0, 0.0, 4.0, 4.0], 4.0, 1.0);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            gpu.draw(&mut pass, &f);
        }
        queue.submit(Some(enc.finish()));
        // 提交成功即通过（设备校验在 submit/present 阶段兜底）。
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
    }

    /// 回归：continuous 圆角指数必须是「饱满方向」(>2)，不能把哨兵 1.38 当指数。
    /// 1.38<2 会让 superellipse 往切角方向收缩 → 小按钮四角像被切掉(八边形)。
    /// GPU 用 n≈2.3 拟合 CPU/Skia 的 cubic k=0.65，三端形状一致。
    #[test]
    fn continuous_corner_exp_is_full_and_matches_cubic() {
        // 1) WGSL 必须定义 CONTINUOUS_EXP，且 sd_round_rect 角部用的是它而非 pow。
        assert!(WGSL.contains("const CONTINUOUS_EXP: f32 = 2.3;"),
            "WGSL 应定义饱满连续圆角指数 2.3");
        assert!(WGSL.contains("pow(m.x / max(rr, 0.001), CONTINUOUS_EXP)"),
            "角部 superellipse 必须用 CONTINUOUS_EXP，不能误用哨兵 pow(1.38)");

        // 2) 数值验证：L^n 范数 n 越大越饱满。取 45° 对角线上的曲率半径探针
        //    r45 = (2)^(-1/n)（单位圆角）：n=1 菱形< n=2 圆 < n=2.3 squircle。
        let r45 = |n: f32| 2.0_f32.powf(-1.0 / n);
        let bevel = r45(1.38);   // 旧实现的错误指数（切角方向）
        let round = r45(2.0);    // 标准 quarter circle
        let full = r45(2.3);     // 修复后的 continuous
        assert!(bevel < round, "1.38 应比圆弧更切角: {bevel:.3} < {round:.3}");
        assert!(full > round, "2.3 应比圆弧更饱满: {full:.3} > {round:.3}");

        // 3) cubic k=0.65 在 45° 处的归一化半径 ≈ 0.74，与 n=2.3 接近(r45≈0.74)。
        //    若有人把指数改回 1.38(r45≈0.61) 或 4.0(r45≈0.84) 都会偏离参考。
        assert!((full - 0.74).abs() < 0.03,
            "n=2.3 的对角线半径应拟合 cubic k=0.65(≈0.74)，got {full:.3}");
    }

    /// 回归：quad_fs / tex_fs 必须走 4× 超采样覆盖率 cov_ss，不能退回单点 cov。
    /// 单点像素中心采样在斜边/弧线上过渡带过窄（约 1px），放大后呈台阶毛刺；
    /// 4× 子采样把过渡带扩展到 ~2.4×、灰阶 42→51，边缘更顺滑。
    #[test]
    fn quad_and_tex_use_supersampled_coverage() {
        assert!(WGSL.contains("fn cov_ss("), "WGSL 必须定义 4× 超采样覆盖率函数");
        assert!(WGSL.contains("cov_ss(in.local, in.half, in.misc.x, in.grad.w, in.misc.y)"),
            "quad_fs 必须用 cov_ss 而非单点 cov");
        assert!(WGSL.contains("cov_ss(in.local, in.half, in.misc.x, in.flags.z, 0.0)"),
            "tex_fs 必须用 cov_ss 而非单点 cov");
        // 2×2 子采样：4 个 ±0.25 偏移，结果 ×0.25 平均。
        assert!(WGSL.contains("let o = 0.25;"), "子采样偏移应为 ±0.25px");
        assert!(WGSL.contains("(cov(d1) + cov(d2) + cov(d3) + cov(d4)) * 0.25"),
            "4 个子采样覆盖率应取平均");
    }

    /// 回归：描边环角度扇区裁剪（CSS border-top-color + border-radius spinner）。
    /// 1) WGSL 定义 arc_mask 且只作用于描边环（misc.y>0）；
    /// 2) 渐变判断必须与描边环互斥（bw<=0），否则 arc 会被误当渐变方向；
    /// 3) 数值验证四扇区按对角线切分、严格 tile 全圆，left 跨 ±180。
    #[test]
    fn stroke_arc_sector_contract() {
        assert!(WGSL.contains("fn arc_mask("), "WGSL 必须定义角度扇区裁剪函数");
        assert!(WGSL.contains("a = a * arc_mask(in.local, vec2f(in.misc.z, in.misc.w))"),
            "quad_fs 必须对描边环施加角度裁剪");
        assert!(WGSL.contains("if (in.misc.y <= 0.0 && (dir.x != 0.0 || dir.y != 0.0))"),
            "渐变判断必须与描边环互斥，避免 arc 扇区被误当渐变方向");

        // CPU 参考实现：与 WGSL arc_mask 同口径（end<start 跨 ±180）。
        fn mask(deg: f32, s: f32, e: f32) -> bool {
            if s == 0.0 && e == 0.0 { return true; }
            if s <= e { deg >= s && deg < e } else { deg >= s || deg < e }
        }
        let sectors: [(f32, f32); 4] = [(-135.0, -45.0), (-45.0, 45.0), (45.0, 135.0), (135.0, -135.0)];
        // 每 1° 扫描全圆：四扇区必须恰好覆盖一次（无缝、无重叠）。
        for deg in -180..180 {
            let hits = sectors.iter().filter(|(s, e)| mask(deg as f32, *s, *e)).count();
            assert_eq!(hits, 1, "角度 {deg}° 应恰好落入一个扇区, got {hits}");
        }
        // 整圈哨兵 [0,0] 对任意角度都命中。
        for deg in [-180.0, -45.0, 0.0, 90.0, 179.0] {
            assert!(mask(deg, 0.0, 0.0), "整圈 arc 应命中 {deg}°");
        }
    }

    /// 回归：纹理缓存必须记录像素尺寸与 premul 标记。
    /// 实例构造（WGSL TexIn misc.zw=tex_w/tex_h、flags.x=premul）从缓存取这两个值；
    /// 曾误填 misc.zw=0，shader 里 uv/max(0,1)=uv（像素当归一化坐标）→ 采样越界
    /// clamp 到透明边缘 → 全部 canvas 图标不可见（visual_flow 大面积 FAIL）。
    /// GPU 离屏像素读回在 llvmpipe 下不可靠，此处固化缓存字段契约；像素级效果
    /// 由 GUI E2E visual_flow 覆盖。
    #[test]
    fn texture_cache_stores_dimensions_and_premul() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);
        let mut f = GpuFrame::new(4, 4, [0.0; 4]);
        f.uploads.push(TexUpload {
            id: 1, key: 7, w: 3, h: 5,
            data: std::sync::Arc::new(vec![255u8; 3 * 5 * 4]),
            premul: true,
        });
        gpu.sync_textures(&f);
        let (_, _, key, w, h, premul) = &gpu.textures[&1];
        assert_eq!(*key, 7);
        assert_eq!((*w, *h), (3.0, 5.0), "缓存必须记录纹理像素尺寸供 UV 归一化");
        assert_eq!(*premul, 1.0, "缓存必须记录 premul 供 shader alpha 处置");
        let mut f2 = GpuFrame::new(4, 4, [0.0; 4]);
        f2.uploads.push(TexUpload {
            id: 2, key: 8, w: 2, h: 2,
            data: std::sync::Arc::new(vec![255u8; 2 * 2 * 4]),
            premul: false,
        });
        gpu.sync_textures(&f2);
        assert_eq!(gpu.textures[&2].5, 0.0);
    }

    #[test]
    fn texture_upload_sync_dedup() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);
        let mut f = GpuFrame::new(4, 4, [0.0; 4]);
        f.uploads.push(TexUpload {
            id: 1, key: 7, w: 4, h: 4,
            data: std::sync::Arc::new(vec![255u8; 4 * 4 * 4]),
            premul: true,
        });
        gpu.sync_textures(&f);
        gpu.sync_textures(&f); // 同 key 不重建
        let mut f2 = GpuFrame::new(4, 4, [0.0; 4]);
        f2.uploads.push(TexUpload {
            id: 1, key: 8, w: 4, h: 4,
            data: std::sync::Arc::new(vec![0u8; 4 * 4 * 4]),
            premul: true,
        });
        gpu.sync_textures(&f2); // key 变化：同 id 同尺寸应复用 texture，仅更新 key
        assert_eq!(gpu.textures.len(), 1, "key 变化不该新增 texture 条目");
        assert_eq!(gpu.textures[&1].2, 8, "key 必须更新为新值");
        assert_eq!((gpu.textures[&1].3, gpu.textures[&1].4), (4.0, 4.0), "尺寸不变");

        // 尺寸变化：必须重建（尺寸字段更新），且仍只有 1 个条目。
        let mut f3 = GpuFrame::new(4, 4, [0.0; 4]);
        f3.uploads.push(TexUpload {
            id: 1, key: 9, w: 2, h: 2,
            data: std::sync::Arc::new(vec![0u8; 2 * 2 * 4]),
            premul: true,
        });
        gpu.sync_textures(&f3);
        assert_eq!(gpu.textures.len(), 1);
        assert_eq!(gpu.textures[&1].2, 9);
        assert_eq!((gpu.textures[&1].3, gpu.textures[&1].4), (2.0, 2.0), "尺寸变化须重建并记录新尺寸");
    }

    #[test]
    fn batch_construction_merges_and_keeps_order() {
        // 纯逻辑批次验证走离屏渲染（无 adapter 时 skip）；此处验证 cull。
        assert!(cull([0.0, 0.0, 0.0, 10.0], 100.0, 100.0), "零宽应剔除");
        assert!(cull([-20.0, 0.0, 10.0, 10.0], 100.0, 100.0), "完全越界应剔除");
        assert!(!cull([10.0, 10.0, 10.0, 10.0], 100.0, 100.0));
    }

    /// 真正读回像素：验证 quad 着色器画出的颜色正确（不是只验证不 panic）。
    #[test]
    fn quad_draw_pixel_readback() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);
        let mut f = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        // 整屏红色 quad，无圆角无描边
        f.quad([0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 0.0, 0.0], [255.0, 0.0, 0.0, 255.0], 0.0, 0.0);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("readback"),
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            gpu.draw(&mut pass, &f);
        }
        // copy 到 buffer
        let row_bytes = 64 * 4;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None, size: (row_bytes * 64) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false,
        });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(64) } },
            wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        );
        queue.submit(Some(enc.finish()));
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely());
        let data = slice.get_mapped_range().expect("buffer map");
        // 中心像素 (16,16)
        let off = (32 * row_bytes + 32 * 4) as usize;
        let px = [data[off], data[off+1], data[off+2], data[off+3]];
        println!("READBACK center pixel = {:?}", px);
        drop(data);
        buf.unmap();
        assert!(px[0] > 200 && px[1] < 50 && px[2] < 50, "quad 应为红色，实际 {:?}", px);
    }

    /// GPU draw 的 CPU 编码成本基线（离屏 pass，含实例构建 + write_buffer + 批次重放）。
    /// 用 200 quad（典型 UI 帧量级）+ 一张纹理，测量每帧提交前的 CPU 侧开销——
    /// 这部分与 GPU 执行速度无关，对真机高刷同样成立。
    /// release: cargo test --release --features gpu --lib bench_gpu_draw_cpu -- --ignored --nocapture
    #[test]
    #[ignore = "release benchmark"]
    fn bench_gpu_draw_cpu() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);

        let mut f = GpuFrame::new(1200, 800, [255.0, 255.0, 255.0, 255.0]);
        for i in 0..200 {
            let x = (i % 20) as f32 * 60.0;
            let y = (i / 20) as f32 * 80.0;
            f.quad([x, y, 50.0, 70.0], [0.0, 0.0, 1200.0, 800.0], [240.0, 240.0, 240.0, 255.0], 4.0, 0.0);
        }
        f.uploads.push(TexUpload {
            id: 1, key: 1, w: 8, h: 8,
            data: std::sync::Arc::new(vec![255u8; 8 * 8 * 4]),
            premul: true,
        });
        f.tex([10.0, 10.0, 32.0, 32.0], [0.0, 0.0, 1200.0, 800.0], 1, [0.0, 0.0, 8.0, 8.0], 0.0, 1.0);
        gpu.sync_textures(&f); // 预热纹理缓存，测量时不再触发上传

        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 1200, height: 800, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());

        let n = 2_000;
        // 预热
        for _ in 0..20 {
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            gpu.draw(&mut pass, &f);
        }
        let t = std::time::Instant::now();
        for _ in 0..n {
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            gpu.draw(&mut pass, &f);
        }
        let per_frame = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("BENCH gpu draw CPU encode (200 quad+1 tex): {:.2} us/frame", per_frame);

        // A/B 对照：测量"每帧新建+清零+写 16KB 渐变表"这段被砍掉的纯成本。
        // 与 draw 整体噪声无关，是确定的每帧收益。
        let n2 = 20_000;
        let t = std::time::Instant::now();
        let mut sink = 0usize;
        for _ in 0..n2 {
            let table = vec![0f32; GRAD_TABLE_FLOATS];
            queue.write_buffer(&gpu.grad_buf, 0, bytes_of(&table));
            sink += table.len();
        }
        let old_cost = t.elapsed().as_secs_f64() * 1e6 / n2 as f64;
        println!("BENCH grad table old per-frame cost (alloc+zero+16KB write): {:.2} us (sink={})", old_cost, sink);
    }

    /// 有渐变帧的 CPU 编码基准：确认 scratch 复用不使渐变帧退化。
    #[test]
    #[ignore = "release benchmark"]
    fn bench_gpu_draw_cpu_with_gradients() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);
        let mut f = GpuFrame::new(1200, 800, [255.0, 255.0, 255.0, 255.0]);
        for i in 0..200 {
            let x = (i % 20) as f32 * 60.0;
            let y = (i / 20) as f32 * 80.0;
            // 每 4 个里 1 个渐变（共 50 个不同渐变，压实 grad 表但不超过 64）
            if i % 4 == 0 {
                f.gradient([x, y, 50.0, 70.0], [0.0, 0.0, 1200.0, 800.0], 0.0, Grad {
                    dx: 1.0, dy: 0.0,
                    stops: vec![[0.0, 255.0, 0.0, 0.0, 255.0], [1.0, 0.0, 0.0, 255.0, 255.0]],
                });
            } else {
                f.quad([x, y, 50.0, 70.0], [0.0, 0.0, 1200.0, 800.0], [240.0, 240.0, 240.0, 255.0], 0.0, 0.0);
            }
        }
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 1200, height: 800, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let n = 2_000;
        let t = std::time::Instant::now();
        for _ in 0..n {
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            gpu.draw(&mut pass, &f);
        }
        let per_frame = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        println!("BENCH gpu draw CPU encode (200 quad, 50 gradients): {:.2} us/frame", per_frame);
    }

    /// 回归：渐变帧后紧跟无渐变帧，跳写 grad buffer 不得污染纯色 quad。
    /// shader 以 dir != 0 判渐变分支，无渐变 quad 不读 grad table；本测试固化
    /// 该契约（scratch 缓冲跨帧复用、渐变表不清零的前提下仍正确）。
    #[test]
    fn grad_skip_upload_does_not_pollute_next_solid_frame() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);

        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());

        let draw_and_read = |gpu: &mut QuadGpu, f: &GpuFrame| -> [u8; 4] {
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, resolve_target: None, depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
                });
                gpu.draw(&mut pass, f);
            }
            let row_bytes = 64 * 4;
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: None, size: (row_bytes * 64) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            enc.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(64) } },
                wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            );
            queue.submit(Some(enc.finish()));
            let slice = buf.slice(..);
            slice.map_async(wgpu::MapMode::Read, |_| {});
            device.poll(wgpu::PollType::wait_indefinitely());
            let data = slice.get_mapped_range().expect("buffer map");
            let off = (32 * row_bytes + 32 * 4) as usize;
            let px = [data[off], data[off+1], data[off+2], data[off+3]];
            drop(data);
            buf.unmap();
            px
        };

        // 第一帧：红→蓝渐变，写入 grad buffer 槽位 0
        let mut f1 = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        f1.gradient([0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 0.0, 0.0], 0.0, Grad {
            dx: 1.0, dy: 0.0,
            stops: vec![[0.0, 255.0, 0.0, 0.0, 255.0], [1.0, 0.0, 0.0, 255.0, 255.0]],
        });
        draw_and_read(&mut gpu, &f1); // 渐变帧：grad_count>0，写 buffer

        // 第二帧：纯绿 quad，dir=(0,0)，grad_count=0 跳写。
        // 即使 grad buffer 残留渐变数据，也不应影响纯色 quad。
        let mut f2 = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        f2.quad([0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 0.0, 0.0], [0.0, 255.0, 0.0, 255.0], 0.0, 0.0);
        let px = draw_and_read(&mut gpu, &f2);
        assert!(px[1] > 200 && px[0] < 50 && px[2] < 50,
            "跳写渐变 buffer 后纯色帧应仍为绿色，实际 {:?}", px);
    }

    /// 图层合成 PoC 的 GPU 侧 CPU 编码对照：
    /// 全量帧（200 静态 quad + 1 光标 quad）vs 缓存合成帧（1 张静态层纹理 + 1 光标 quad）。
    /// 静态层纹理按 (id,key) 缓存，只在预热时上传一次，测量帧零上传。
    /// 测的是 draw 的 CPU 编码成本（与 GPU 执行速度无关，真机高刷同样成立）。
    /// release: cargo test --release --features gpu --lib bench_layer_cache_gpu -- --ignored --nocapture
    #[test]
    #[ignore = "release benchmark"]
    fn bench_layer_cache_gpu() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);

        const W: u32 = 1200;
        const H: u32 = 800;
        // 全量帧：200 静态 quad + 1 光标
        let mut full = GpuFrame::new(W, H, [240.0, 240.0, 240.0, 255.0]);
        for i in 0..200 {
            let x = (i % 20) as f32 * 60.0;
            let y = (i / 20) as f32 * 80.0;
            let v = 40.0 + (i % 12) as f32 * 15.0;
            full.quad([x, y, 50.0, 70.0], [0.0, 0.0, W as f32, H as f32],
                [v, v, 255.0, 255.0], 4.0, 0.0);
        }
        full.quad([4.0, 4.0, 6.0, 14.0], [0.0, 0.0, W as f32, H as f32],
            [255.0, 0.0, 0.0, 255.0], 0.0, 0.0);

        // 缓存合成帧：1 张静态层纹理 + 1 光标
        let mut cached = GpuFrame::new(W, H, [240.0, 240.0, 240.0, 255.0]);
        cached.uploads.push(TexUpload {
            id: 1000, key: 1, w: W, h: H,
            data: std::sync::Arc::new(vec![255u8; (W * H * 4) as usize]),
            premul: true,
        });
        cached.tex([0.0, 0.0, W as f32, H as f32], [0.0, 0.0, W as f32, H as f32],
            1000, [0.0, 0.0, W as f32, H as f32], 0.0, 1.0);
        cached.quad([4.0, 4.0, 6.0, 14.0], [0.0, 0.0, W as f32, H as f32],
            [255.0, 0.0, 0.0, 255.0], 0.0, 0.0);

        // 预热：上传静态层纹理 + 预热管线
        gpu.sync_textures(&cached);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: W, height: H, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        // f: GpuFrame 引用；每次新建 encoder + pass（模拟真实每帧提交）
        macro_rules! encode_frame {
            ($enc:ident, $f:expr) => {{
                let mut p = $enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view, resolve_target: None, depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
                });
                gpu.draw(&mut p, $f);
            }};
        }
        for _ in 0..20 {
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            encode_frame!(enc, &full);
            let mut enc2 = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            encode_frame!(enc2, &cached);
        }

        let n = 2_000;
        let t = std::time::Instant::now();
        for _ in 0..n {
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            encode_frame!(enc, &full);
        }
        let full_us = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        let t = std::time::Instant::now();
        for _ in 0..n {
            let mutable = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            #[allow(unused_mut)]
            let mut enc = mutable;
            encode_frame!(enc, &cached);
        }
        let cached_us = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        println!(
            "BENCH layer cache GPU encode (200 quad+1 cursor vs 1 tex+1 cursor): \
             full {:.2} us/frame, cached {:.2} us/frame, {:.2}x",
            full_us, cached_us, full_us / cached_us
        );
    }

    /// P3-7 回归：纹理表必须淘汰不再引用的 id（canvas 换 id / 视频切源）。
    #[test]
    fn textures_evict_unused_ids() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);

        // 帧1：上传并引用 id=1、id=2 两张纹理。
        let mut f1 = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        for id in [1u32, 2u32] {
            f1.uploads.push(TexUpload {
                id, key: id as u64, w: 2, h: 2,
                data: std::sync::Arc::new(vec![255u8; 2 * 2 * 4]),
                premul: true,
            });
            f1.tex([0.0, 0.0, 4.0, 4.0], [0.0, 0.0, 0.0, 0.0], id, [0.0, 0.0, 2.0, 2.0], 0.0, 1.0);
        }
        gpu.sync_textures(&f1);
        assert_eq!(gpu.textures.len(), 2, "帧1 应注册两张纹理");

        // 帧2：只剩 id=2 被 prim 引用（id=1 不再上传也不再引用）。
        let mut f2 = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        f2.tex([0.0, 0.0, 4.0, 4.0], [0.0, 0.0, 0.0, 0.0], 2, [0.0, 0.0, 2.0, 2.0], 0.0, 1.0);
        gpu.sync_textures(&f2);
        assert_eq!(gpu.textures.len(), 1, "帧2 应淘汰未引用的 id=1");
        assert!(gpu.textures.contains_key(&2), "帧2 仍引用的 id=2 应保留（跨帧复用不在 uploads）");
    }

    /// 回归：screen uniform 必须能在 begin_render_pass 之前预写，且带缓存。
    /// DX12/WARP 上 pass 内 write_buffer 当前 pass 读不到（shader 读到 0 → quad
    /// 全被裁掉只剩背景色）。prepare_screen 是修复的核心：宿主在开 pass 前调它。
    /// 这里锁定两点：(1) 写入值 = [w,h,0,0]；(2) 同尺寸不重复 upload。
    #[test]
    fn prepare_screen_writes_viewport_and_skips_same_size() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(gpu.screen_cache.get(), None, "新建实例应无缓存");

        let f = GpuFrame::new(640, 816, [0.0, 0.0, 0.0, 255.0]);
        gpu.prepare_screen(&f);
        assert_eq!(gpu.screen_cache.get(), Some((640, 816)), "预写后缓存应记录尺寸");

        // 同尺寸再调：缓存命中，不重复 upload（缓存值不变即证明命中分支生效）。
        let f_same = GpuFrame::new(640, 816, [0.0, 0.0, 0.0, 255.0]);
        gpu.prepare_screen(&f_same);
        assert_eq!(gpu.screen_cache.get(), Some((640, 816)));

        // 尺寸变化：必须重写并更新缓存。
        let f2 = GpuFrame::new(800, 600, [0.0, 0.0, 0.0, 255.0]);
        gpu.prepare_screen(&f2);
        assert_eq!(gpu.screen_cache.get(), Some((800, 600)), "尺寸变化应重写缓存");

        // 0 尺寸按 1 处理，避免 max(screen.xy,1) 边界。
        let f0 = GpuFrame::new(0, 0, [0.0, 0.0, 0.0, 255.0]);
        gpu.prepare_screen(&f0);
        assert_eq!(gpu.screen_cache.get(), Some((1, 1)));
    }

    /// 回归：quad 绘制结束后 scissor 必须复位到全屏，否则同 pass 后续 glyphon
    /// 文字（不设 scissor）被最后一批的 clip 裁掉——分层交替时整段文字消失。
    /// 像素验证：先画一个 clip 到左上角的红 quad，再画一个无 clip 的绿 quad
    /// （两次 draw 独立调用，复用同一 pass 以暴露 scissor 残留）；若 draw 末尾
    /// 未复位，绿 quad 会被红 quad 的 clip 裁掉，右下探针读不到绿色。
    #[test]
    fn draw_resets_scissor_after_clipped_batch() {
        let Some((device, queue)) = pollster::block_on(device_or_skip()) else { return };
        let mut gpu = QuadGpu::new(device.clone(), queue.clone(), wgpu::TextureFormat::Rgba8Unorm);
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scissor-test"),
            size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());

        // 帧1：clip 到左上 32x32 的红 quad（其批次把 scissor 设到左上）。
        let mut f1 = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        f1.quad([0.0, 0.0, 32.0, 32.0], [0.0, 0.0, 32.0, 32.0], [255.0, 0.0, 0.0, 255.0], 0.0, 0.0);
        // 帧2：无 clip 的满屏绿 quad。
        let mut f2 = GpuFrame::new(64, 64, [0.0, 0.0, 0.0, 255.0]);
        f2.quad([0.0, 0.0, 64.0, 64.0], [0.0, 0.0, 0.0, 0.0], [0.0, 255.0, 0.0, 255.0], 0.0, 0.0);

        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            // 宿主预写（修复后路径）：两次 draw 前各预写一次。
            gpu.prepare_screen(&f1);
            gpu.draw(&mut pass, &f1);
            gpu.prepare_screen(&f2);
            gpu.draw(&mut pass, &f2);
        }
        queue.submit(Some(enc.finish()));
        let _ = device.poll(wgpu::PollType::wait_indefinitely());

        // 用 Offscreen 无法直接读这张自建 texture，改用 copy_texture_to_buffer 回读右下角。
        let bytes_per_row = 64u32 * 4;
        let padded = (bytes_per_row + 255) / 256 * 256;
        let rb = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("scissor-readback"),
            size: (padded * 64) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc2 = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc2.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &rb, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(64) } },
            wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        );
        queue.submit(Some(enc2.finish()));
        let slice = rb.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        let mapped = slice.get_mapped_range().expect("buffer map");
        // 右下角 (56,56)：若 scissor 未复位，会被帧1 的左上 clip 裁掉 → 读到黑。
        let idx = (56usize * padded as usize) + 56 * 4;
        let px = &mapped[idx..idx + 4];
        assert!(px[1] > 200 && px[0] < 60,
            "draw 末尾应复位 scissor，右下角应为绿色（未被前一批 clip 裁剪），got {px:?}");
    }
}
