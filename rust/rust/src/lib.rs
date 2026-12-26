//! GX 的 Rust 渲染后端 —— C ABI 入口。
//!
//! Go 侧通过 cgo 调用：
//!   - gx_window_new(w, h, title)        创建窗口句柄（同时创建事件循环并注入 proxy）
//!   - gx_window_draw(handle, buf, len)  传入二进制场景帧（零拷贝解析）
//!   - gx_window_pump(handle)            非阻塞泵一轮 winit 事件（P4 目标态：Host 轮询驱动）
//!   - gx_window_close(handle)           请求关闭
//!   - gx_window_set_event_cb(cb, ctx)   注册事件回调（click/IME/backspace）
//!
//! 线程模型（P4 目标态）：事件循环在 gx_window_new 创建、由 gx_window_pump 在
//! Host 主循环 goroutine 上逐轮非阻塞泵（winit pump_events 嵌入宿主 API）；
//! 创建与泵同线程（Handle.Render → Handle.Run 串行约定保证）。不再有自驱
//! gx_window_pump 非阻塞拉模式（无 gx_window_run 阻塞循环）；多窗口 = 多窗口
//! 各持一个事件循环实例，由同一 Host 主循环交替泵（单一 UI Loop 不变量在 Go
//! 侧 Host 实现）。全部 C ABI 导出经 ffi_guard! 包裹，panic 转安全错误码。
//!
//! 帧传输与生命周期（评审 P0）：
//!   - draw() 把帧 push 进 FIFO 队列并通过 EventLoopProxy 唤醒事件循环；事件循环
//!     每次 redraw 排空队列、按顺序 apply，杜绝单槽覆盖导致的增量丢失。
//!   - Backend 用 Arc 引用计数管理：close 只发退出请求，不释放内存；pump 观测到
//!     Exit 后清空渲染器槽；内存由 gx_window_destroy 释放，消除 use-after-free。
//!   - 重绘改为事件驱动：新帧/尺寸/交互状态/动画/视频才请求重绘，静止时停止。

mod background;
mod binprotocol;
mod canvas;
mod canvas_bitmap;
/// 屏幕/窗口捕获与窗口枚举（PixPin 类能力的采集地基）。
mod capture;
/// 取色、标注绘制与图像滤镜（PixPin 类截图编辑的纯 Rust 后端能力）。
mod pixpin_filters;
/// 全局鼠标/键盘输入事件流（框选、取色放大镜、Win+拖动贴图、动作录制）。
mod global_input;
mod drag;
/// 真实字形栅格化 + 字形 Atlas（glyphon 替换 · 阶段 B.2）。
/// 产出 TexUpload + GlyphPlacement 注入统一绘制序列，不依赖 wgpu/glyphon 主路径。
mod glyph_atlas;
mod image;
mod inspector_overlay;
mod layout;
mod paint;
mod passthrough;
mod mem;
mod perf;
mod platform;
mod repaint;
mod protocol;
mod render;
mod scene;
mod scroll_physics;
mod spring;
mod svg_pick;
mod style;
mod gesture;
mod text_effects;
/// 统一文本输入事件模型（GPUI InputHandler 语义映射）：平台无关的命令/会话/序号建模，
/// 只做事件翻译与信封附加，不含编辑算法、不持有权威文本。渐进替换 lib.rs 现有 IME/Keyboard 分支用。
mod text_input;
mod util;
mod video;
mod audio;
mod playclock;
#[cfg(target_os = "windows")]
mod audio_output_win;
mod wrap;
// 平台 SurfaceProvider（阶段 5/6）：由外部宿主（NDK/JNI、iOS 工程、浏览器
// JS glue）构造与消费，本 crate 内部（除测试）不构造——抑制 dead_code。
#[allow(dead_code)]
mod android_surface;
/// Android C ABI（阶段 5 Go 集成层）：gx_android_* 直通渲染内核。
mod android_abi;
/// Android target 的桌面 ABI stub（保证 backend/rust/go 的 ffi.go 可链接）。
#[cfg(target_os = "android")]
mod android_stubs;
#[allow(dead_code)]
mod ios_surface;
#[allow(dead_code)]
mod web_surface;

#[cfg(test)]
mod tests_surface;

use raw_window_handle::{HasRawDisplayHandle as _, HasRawWindowHandle as _};
use render::Renderer;
use std::collections::VecDeque;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uchar, c_void};
use std::sync::{Arc, Mutex};
use wgpu::SurfaceConfiguration;
#[cfg(not(target_os = "android"))]
use winit::{
    dpi::LogicalSize,
    event::{ElementState, Ime, MouseButton, WindowEvent},
    event_loop::{EventLoop, EventLoopProxy},
    keyboard::Key,
    platform::pump_events::EventLoopExtPumpEvents,
    window::Window,
};

/// P2-4：C ABI panic 兜底。Rust 1.81+ 起 extern "C" 内 unwind 会直接 abort
/// 整个宿主进程；此宏把函数体包进 catch_unwind，panic 时返回一个类型匹配的
/// 安全默认值（错误码 / null / 0），绝不跨 FFI 边界 unwind。
///
/// 用法：`ffi_guard!(-1, { ...原函数体... })`；body 内的 `return x;` 从闭包返回，
/// 语义等价。`gx_window_pump` 有自己的 catch_unwind（需保留 el_slot 恢复逻辑），
/// 不套此宏。
#[macro_export]
macro_rules! ffi_guard {
    ($default:expr, $body:block) => {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)) {
            Ok(v) => v,
            Err(_) => {
                eprintln!("[rust-backend] FFI panic caught, returning safe default");
                $default
            }
        }
    };
    // void 返回：吞掉 panic，仅记日志。
    ($body:block) => {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)) {
            Ok(()) => {}
            Err(_) => eprintln!("[rust-backend] FFI panic caught in void export"),
        }
    };
}

#[cfg(not(target_os = "android"))]
/// winit 平台适配层（BACKEND_ARCHITECTURE_V2 §七）：把 winit Window 适配成
/// 渲染内核的平台无关 SurfaceProvider。渲染内核（render.rs）不再 import
/// winit——未来 Android NDK / iOS CAMetalLayer 宿主各写一个同款适配器，
/// Renderer 一行不改。
struct WinitSurface {
    window: Arc<Window>,
}
// #[allow(deprecated)]：SurfaceProvider 的契约就是 raw handle（wgpu
// SurfaceTargetUnsafe::RawHandle 的输入），rwh 0.6 标记 deprecated 的
// HasRawDisplayHandle/HasRawWindowHandle 正是完成此转换的官方路径。
#[allow(deprecated)]
#[cfg(not(target_os = "android"))]
impl crate::render::SurfaceProvider for WinitSurface {
    fn pixel_size(&self) -> (u32, u32) {
        let s = self.window.inner_size();
        (s.width, s.height)
    }
    /// 逻辑尺寸（点）：物理像素 / scale_factor——E2E 快照与逻辑布局对齐。
    fn logical_size(&self) -> (f32, f32) {
        let s = self.window.inner_size();
        let scale = self.window.scale_factor();
        (
            (s.width as f64 / scale) as f32,
            (s.height as f64 / scale) as f32,
        )
    }
    /// 物理像素 / 逻辑点倍率（hiDPI）：与 logical_size 的除数同源，保证绘制端
    /// `f.scale(scale)` 放大与命中端逆变换用同一个值。Android/iOS 均已实现，
    /// 桌面端此前缺失导致 scale 恒为 1（高 DPI 屏上布局与物理像素错位）。
    fn scale(&self) -> f32 {
        self.window.scale_factor() as f32
    }
    fn raw_display_handle(&self) -> raw_window_handle::RawDisplayHandle {
        self.window.raw_display_handle().expect("display handle")
    }
    fn raw_window_handle(&self) -> raw_window_handle::RawWindowHandle {
        self.window.raw_window_handle().expect("window handle")
    }
    fn request_redraw(&self) {
        self.window.request_redraw();
    }
}

/// 从任意线程投递给事件循环的用户事件（评审 P0/P1）。
/// Wake：有新帧或需要重绘；Close：请求事件循环退出。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GxEvent {
    Wake,
    Close,
}

/// 队列积压阈值（BACKEND_ARCHITECTURE_V2 §六.2：有界队列 + FullSync 恢复）。
/// 约等于 60fps 下 2 秒的积压。超过阈值执行背压：丢弃全部未消费增量帧并置
/// needs_fullsync，Go Host 在下一帧用最新 Root 全量重建镜像，双方恢复一致。
/// 高刷 UI 的正确目标是「及时显示最新的正确状态」，而不是把每个中间画面排队
/// 播完——无限 FIFO 只会让画面越来越落后。
const MAX_PENDING_FRAMES: usize = 120;

/// 共享帧状态：FIFO 队列保证增量不丢；proxy 用于跨线程唤醒；shutdown 用于优雅退出。
struct FrameQueue {
    /// 待消费帧队列（FIFO）。draw push_back，redraw drain 全部按序 apply。
    pending: VecDeque<Vec<u8>>,
    /// 事件循环代理（run 启动后注入）。draw/close 经它唤醒事件循环。
    #[cfg(not(target_os = "android"))]
    proxy: Option<EventLoopProxy<GxEvent>>,
    /// 已收到退出请求。
    shutdown: bool,
    /// 是否已有一个 Wake 在途，避免高频 draw 堆积大量 wake 消息。
    wake_in_flight: bool,
    /// 已成功 apply 的帧数（诊断用）。
    applied: u64,
    // ---- 队列积压 / 延迟指标（评审 P1）----
    /// 累计提交帧数。
    submitted: u64,
    /// 历史最大积压帧数。
    peak_pending: usize,
    /// 提交时队列已达到阈值的次数（过载计数）。
    overload_events: u64,
    /// 提交到消费的最大延迟（毫秒）。
    max_latency_ms: u64,
    /// 当前批次最早一帧的入队时间（用于计算提交→消费延迟）。
    first_enqueue: Option<std::time::Instant>,
    /// 过载背压后请求的 FullSync：Go 侧经 gx_window_take_fullsync 取走（读后清零），
    /// 下一帧携带全量 Root 重建镜像。
    needs_fullsync: bool,
}

impl FrameQueue {
    fn new() -> Self {
        FrameQueue {
            pending: VecDeque::new(),
            #[cfg(not(target_os = "android"))]
            proxy: None,
            shutdown: false,
            wake_in_flight: false,
            applied: 0,
            submitted: 0,
            peak_pending: 0,
            overload_events: 0,
            max_latency_ms: 0,
            first_enqueue: None,
            needs_fullsync: false,
        }
    }

    /// 入队一帧并记录积压 / 延迟指标。过载只计数不丢帧——增量帧必须保序。
    fn enqueue(&mut self, frame: Vec<u8>) {
        if self.pending.is_empty() {
            self.first_enqueue = Some(std::time::Instant::now());
        }
        if self.pending.len() >= MAX_PENDING_FRAMES {
            self.overload_events += 1;
            // 背压：丢弃全部未消费增量帧并请求 FullSync。被丢弃帧的后效由
            // 全量帧完整覆盖，不会永久失步——这与「直接删除某个中间帧」不同：
            // 后者的后续增量依赖它，必须配 FullSync 才能安全恢复。
            self.pending.clear();
            self.first_enqueue = None;
            self.needs_fullsync = true;
        }
        self.pending.push_back(frame);
        self.submitted += 1;
        if self.pending.len() > self.peak_pending {
            self.peak_pending = self.pending.len();
        }
    }

    /// 排空全部待消费帧，并结算本批次的提交→消费延迟。
    fn drain_all(&mut self) -> Vec<Vec<u8>> {
        if let Some(t0) = self.first_enqueue.take() {
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let ms = ms.min(u64::MAX as f64) as u64;
            if ms > self.max_latency_ms {
                self.max_latency_ms = ms;
            }
        }
        self.pending.drain(..).collect()
    }

    /// 取走过载恢复请求（读后清零）。true 表示镜像已因背压丢帧失步，
    /// Go Host 下一帧必须携带 FullSync（全量 Root）。
    fn take_fullsync(&mut self) -> bool {
        let need = self.needs_fullsync;
        self.needs_fullsync = false;
        need
    }

    /// 诊断快照：[submitted, applied, peak_pending, overload_events, max_latency_ms]。
    fn stats(&self) -> [u64; 5] {
        [
            self.submitted,
            self.applied,
            self.peak_pending as u64,
            self.overload_events,
            self.max_latency_ms,
        ]
    }

    /// 唤醒事件循环请求一次重绘。Wake 消息合并：已有在途则不再发。
    fn wake(&mut self, ev: GxEvent) {
        let need = match ev {
            GxEvent::Wake => !self.wake_in_flight,
            GxEvent::Close => true, // Close 必须每次都发，确保能退出
        };
        if !need {
            return;
        }
        #[cfg(not(target_os = "android"))]
        if let Some(p) = &self.proxy {
            if p.send_event(ev).is_ok() && ev == GxEvent::Wake {
                self.wake_in_flight = true;
            }
        }
        #[cfg(target_os = "android")]
        {
            let _ = ev; // Android 无 winit proxy：唤醒由宿主 paintClock 驱动
        }
    }
}

pub type EventCallback = Option<extern "C" fn(*const c_char, *mut c_void)>;

// ---- P4.6 present 线程化：surface 独占的专用渲染线程 ----
//
// Fifo 的 get_current_texture 在背压时会阻塞到下一 vblank——这是帧节奏对齐
// 屏幕刷新率的物理机制，但若发生在事件循环线程（pump 的 RedrawRequested 内），
// 就会卡死整个 UI 线程：输入不泵、其它窗口不被轮询、Close 处理不了。
// PresentHub 把 surface 从 Renderer 移交给专用渲染线程：
//
//   prepare（事件循环线程，CPU）：apply → 布局/文本整形 → GpuFrame+FrameText → tx
//   present（渲染线程，GPU）：get_current_texture（阻塞，不持锁）→
//                            持锁 encode（形状 + render_frame_text
//                            内 glyphon prepare→render→trim 原子配对）→
//                            submit → present
//
// busy 标志 + Condvar 构成节流门：gx_window_draw 在上一帧未上屏前短暂等待
// （100ms 超时兜底），UI 线程节奏与屏幕刷新率对齐；事件循环在帧间自由泵事件，
// 多窗口各自轮询互不拖累。锁序约定：renderer → surface → config（无环）。

/// 渲染线程消息：帧数据（GpuFrame + 随帧文本载荷）/ surface 尺寸重配置 /
/// present 模式切换 / 关闭。
/// Resize 携带新尺寸（真相源由消息载荷带入，避免跨线程写 hub.config 的竞态）。
/// P4.7 文本随帧走：文本载荷与 GpuFrame 一一对应入队，present 线程
/// render_frame_text 内 prepare→render→trim 原子配对——通道深度不再影响
/// 文本正确性（修复「文本时有时无」的根因）。
enum PresentMsg {
    Frame(gx_gpu::GpuFrame, crate::render::FrameText),
    Resize { width: u32, height: u32 },
    PresentMode(wgpu::PresentMode),
    Shutdown,
}

struct PresentHub {
    /// surface 独占槽：start_present_thread 填充，仅渲染线程访问。
    surface: std::sync::Mutex<Option<wgpu::Surface<'static>>>,
    /// surface 配置真相源（尺寸 / present 模式）；Renderer 端 config 仅存尺寸。
    config: std::sync::Mutex<SurfaceConfiguration>,
    /// 本 surface 支持的 present 模式集合（创建期查询；gx_window_set_vsync 校验）。
    present_modes: std::sync::Mutex<Vec<wgpu::PresentMode>>,
    /// 渲染线程是否持有未完成帧（Frame recv 后、present 前为 true）。
    busy: std::sync::atomic::AtomicBool,
    /// busy false 边沿通知（draw 节流门等待点）。
    idle_mu: std::sync::Mutex<()>,
    idle: std::sync::Condvar,
    /// 渲染线程命令通道（gate 限流下深度 ≤1；无界避免丢帧丢纹理上传）。
    tx: std::sync::Mutex<Option<std::sync::mpsc::Sender<PresentMsg>>>,
    handle: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl PresentHub {
    fn new() -> std::sync::Arc<PresentHub> {
        std::sync::Arc::new(PresentHub {
            surface: std::sync::Mutex::new(None),
            config: std::sync::Mutex::new(SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: wgpu::TextureFormat::Bgra8Unorm,
                width: 1,
                height: 1,
                present_mode: wgpu::PresentMode::Fifo,
                alpha_mode: wgpu::CompositeAlphaMode::Opaque,
                color_space: wgpu::SurfaceColorSpace::Auto,
                view_formats: vec![],
                desired_maximum_frame_latency: 2,
            }),
            present_modes: std::sync::Mutex::new(vec![]),
            busy: std::sync::atomic::AtomicBool::new(false),
            idle_mu: std::sync::Mutex::new(()),
            idle: std::sync::Condvar::new(),
            tx: std::sync::Mutex::new(None),
            handle: std::sync::Mutex::new(None),
        })
    }

    /// 节流门：渲染线程仍有未完成帧时等待其上屏（最多 100ms，异常兜底）。
    fn wait_present_idle(&self) {
        if !self.busy.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        let g = self.idle_mu.lock().unwrap();
        let _ = self.idle.wait_timeout_while(
            g,
            std::time::Duration::from_millis(100),
            |_| self.busy.load(std::sync::atomic::Ordering::Acquire),
        );
    }

    /// P2-5：present 完成后置 idle 并通知等待方。必须在持有 idle_mu 时
    /// notify_all——否则等待方在「释放锁→实际挂起」之间会漏掉通知，只能等
    /// 满 100ms 超时（60/120fps 下 6~12 帧的可见抖动）。持锁通知消除丢唤醒。
    fn mark_idle(&self) {
        let _g = self.idle_mu.lock().unwrap();
        self.busy.store(false, std::sync::atomic::Ordering::Release);
        self.idle.notify_all();
    }

    /// 提交一帧给渲染线程（prepare 完成后调用）。
    fn submit(&self, frame: gx_gpu::GpuFrame, text: crate::render::FrameText) {
        // busy 在 submit 时即置位（而非 present 线程 recv 后）：gx_window_draw
        // 的节流门从 submit 起就拦住下一帧，覆盖 submit→recv 的空窗——
        // 旧实现该窗口内 busy=false，节流门放行导致通道积压多帧。
        self.busy.store(true, std::sync::atomic::Ordering::Release);
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(PresentMsg::Frame(frame, text));
        }
    }

    /// 请求渲染线程按新尺寸重配置 surface（窗口 resize 后）。
    /// 尺寸经消息载荷带入，渲染线程收到后更新 hub.config 真相源再 configure。
    fn request_reconfigure(&self, width: u32, height: u32) {
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(PresentMsg::Resize { width, height });
        }
    }

    /// 切换 present 模式：写入配置真相源并通知渲染线程重配置。
    fn apply_present_mode(&self, mode: wgpu::PresentMode) {
        self.config.lock().unwrap().present_mode = mode;
        if let Some(tx) = self.tx.lock().unwrap().as_ref() {
            let _ = tx.send(PresentMsg::PresentMode(mode));
        }
    }

    /// 通知渲染线程退出并等待结束（幂等；pump Exit 与 destroy 都调用）。
    fn shutdown(&self) {
        if let Some(tx) = self.tx.lock().unwrap().take() {
            let _ = tx.send(PresentMsg::Shutdown);
        }
        if let Some(h) = self.handle.lock().unwrap().take() {
            let _ = h.join();
        }
    }
}

/// 渲染线程主循环：独占 surface 的 acquire/present，短暂持锁 encode。
fn start_present_thread(
    hub: std::sync::Arc<PresentHub>,
    renderer: std::sync::Arc<std::sync::Mutex<Option<Renderer>>>,
    surface: wgpu::Surface<'static>,
    config: SurfaceConfiguration,
    present_modes: Vec<wgpu::PresentMode>,
) {
    *hub.surface.lock().unwrap() = Some(surface);
    *hub.config.lock().unwrap() = config;
    *hub.present_modes.lock().unwrap() = present_modes;
    let (tx, rx) = std::sync::mpsc::channel::<PresentMsg>();
    *hub.tx.lock().unwrap() = Some(tx);
    let hub_for_loop = hub.clone();
    let handle = std::thread::Builder::new()
        .name("gx-present".into())
        .spawn(move || present_loop(hub_for_loop, renderer, rx))
        .expect("spawn gx-present thread");
    *hub.handle.lock().unwrap() = Some(handle);
}

fn present_loop(
    hub: std::sync::Arc<PresentHub>,
    renderer: std::sync::Arc<std::sync::Mutex<Option<Renderer>>>,
    rx: std::sync::mpsc::Receiver<PresentMsg>,
) {
    for msg in rx {
        match msg {
            PresentMsg::Shutdown => break,
            PresentMsg::Resize { width, height } => {
                // 尺寸真相源由消息载荷带入（pump 线程不跨线程写 config）：
                // 更新 hub.config 后按新尺寸重配置 surface。
                {
                    let mut cfg = hub.config.lock().unwrap();
                    cfg.width = width.max(1);
                    cfg.height = height.max(1);
                }
                let cfg = hub.config.lock().unwrap().clone();
                if let Some(g) = renderer.lock().unwrap().as_ref() {
                    if let Some(s) = hub.surface.lock().unwrap().as_ref() {
                        s.configure(&g.device, &cfg);
                    }
                }
            }
            PresentMsg::PresentMode(_) => {
                // present 模式已由 apply_present_mode 写入 hub.config，
                // 这里按真相源重配置（消息载荷仅作 wake 触发）。
                let cfg = hub.config.lock().unwrap().clone();
                if let Some(g) = renderer.lock().unwrap().as_ref() {
                    if let Some(s) = hub.surface.lock().unwrap().as_ref() {
                        s.configure(&g.device, &cfg);
                    }
                }
            }
            PresentMsg::Frame(mut frame, text) => {
                // busy 已在 submit 时置位（节流门覆盖 submit→recv 空窗）。
                // acquire：Fifo 背压阻塞点。不持任何渲染器锁——UI 线程在等待
                // 期间自由泵事件、prepare 下一帧。
                let cfg = hub.config.lock().unwrap().clone();
                // resize 竞态：队列里可能残留按旧尺寸构建的帧（旧 1400×860），
                // surface 已 reconfigure 到新尺寸（1200×700）。scissor 按 frame
                // 尺寸裁到 1400×860 会超出 render target，wgpu 校验 panic →
                // present 线程 panic → state 锁 poison → 全部事件处理连锁失败。
                // 帧尺寸对齐到 surface 真相源，矩形被 clamp 进 target，绝不越界。
                if frame.w != cfg.width || frame.h != cfg.height {
                    frame.w = cfg.width;
                    frame.h = cfg.height;
                }
                let tex = {
                    let guard = hub.surface.lock().unwrap();
                    match guard.as_ref() {
                        Some(s) => match s.get_current_texture() {
                            wgpu::CurrentSurfaceTexture::Success(t) => Some(t),
                            wgpu::CurrentSurfaceTexture::Suboptimal(t) => Some(t),
                            other => {
                                eprintln!("[rust-backend] get_current_texture: {other:?}");
                                None
                            }
                        },
                        None => None,
                    }
                };
                let Some(tex) = tex else {
                    // surface 缺失/出错：按当前配置重建（Outdated 自愈），跳过本帧。
                    if let Some(g) = renderer.lock().unwrap().as_ref() {
                        if let Some(s) = hub.surface.lock().unwrap().as_ref() {
                            s.configure(&g.device, &cfg);
                        }
                    }
                    hub.mark_idle();
                    continue;
                };
                let view = tex.texture.create_view(&Default::default());
                {
                    // 短暂持锁 encode：gpu.draw 需要 &mut（纹理上传在 draw 内完成）。
                    // 持锁时长 = CPU 编码时长（亚毫秒级），与 acquire/present 隔离。
                    let mut slot = renderer.lock().unwrap();
                    if let Some(r) = slot.as_mut() {
                        // screen uniform 必须在 begin_render_pass 之前逐层预写：
                        // pass 内 write_buffer 当前 pass 读不到（DX12/WARP 实测读到 0，
                        // quad 全被裁掉只剩背景色）。每层独立 screen_buf，逐层写。
                        r.prepare_layers(&frame, &text);
                        let mut enc = r
                            .device
                            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                                label: None,
                            });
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
                            // 分层绘制：每层 quad→text 交替，上层面板天然遮挡下层文字；
                            // prepare→render→trim 在 renderer 锁内背靠背原子配对。
                            if let Err(e) = r.draw_frame(&mut pass, &frame, &text) {
                                eprintln!("[rust-backend] draw_frame: {e}");
                            }
                        }
                        r.queue.submit(Some(enc.finish()));
                        // wgpu 30：SurfaceTexture 必须显式传入 Queue::present 才会上屏
                        // （Drop 只做 texture_discard，不会 present）。
                        r.queue.present(tex);
                    } else {
                        drop(tex);
                    }
                }
                hub.mark_idle();
            }
        }
    }
}

/// 窗口外观配置（经 C ABI 由 Go 侧 WindowConfig 翻译而来）。
/// decorated 用 i32 三态：-1=未设置(用默认 true)，0=无边框，1=有边框，
/// 以兼容"未设置"与"明确 false"的区分（Go 侧 Decorated *bool）。
#[derive(Clone, Copy)]
struct WindowStyle {
    decorated: i32,
    transparent: bool,
    always_on_top: bool,
    opacity: f32,
    /// 初始可见性：预热常驻窗口（截图贴图类工具的待命子进程）以隐藏状态创建，
    /// 触发时经 gx_window_ctl_set_visible 显示，消除每次冷启动的建窗/初始化延迟。
    visible: bool,
}

impl Default for WindowStyle {
    fn default() -> Self {
        WindowStyle {
            decorated: -1,
            transparent: false,
            always_on_top: false,
            opacity: 0.0,
            visible: true,
        }
    }
}

struct Backend {
    /// 渲染模式：false=wgpu 离屏/窗口（默认）；true=CPUI 纯 CPU + softbuffer 上屏。
    /// CPU 模式下不创建 wgpu surface、不启动 present 线程，窗口像素由 softbuffer 直写。
    cpu_mode: bool,
    /// 共享帧队列（FIFO）+ 事件循环唤醒 + 退出标志
    queue: Arc<Mutex<FrameQueue>>,
    cb: Arc<Mutex<EventCallback>>,
    cb_ctx: Arc<Mutex<*mut c_void>>,
    width: u32,
    height: u32,
    title: String,
    style: WindowStyle,
    /// 渲染器共享句柄：首次 pump 的 resumed 创建后填充；debug 导出 /
    /// 帧时钟等 C ABI 在泵运行期间经它访问（pump Exit 后置 None）。
    renderer: Arc<Mutex<Option<Renderer>>>,
    /// present 独占槽（P4.6 present 线程化）：surface 移交专用渲染线程，
    /// get_current_texture 的 Fifo 背压阻塞只发生在渲染线程。
    hub: Arc<PresentHub>,
    /// VSync/present 模式请求（0=Fifo 1=Mailbox 2=Immediate；P4.5 VSyncControl）。
    /// gx_window_set_vsync 写入：渲染器已创建则立即 reconfigure，否则首窗 resumed 应用。
    vsync: Arc<std::sync::atomic::AtomicU8>,
    /// 鼠标穿透模式（MousePassthrough）：0=关 1=整窗 2=区域级。窗口未创建时先
    /// 缓存，resumed 应用整窗级；区域级由每帧 RedrawRequested 用内容矩形应用。
    passthrough: Arc<std::sync::atomic::AtomicU8>,
    /// IME 允许标志（0=关 1=开）：默认关，只在文本输入节点获焦时由
    /// gx_window_set_ime_allowed 打开。旧实现建窗即无条件 set_ime_allowed(true)，
    /// 导致画布/按钮焦点也吞键（P1-3）。窗口未创建时先缓存，resumed 应用。
    ime_allowed: Arc<std::sync::atomic::AtomicU8>,
    /// IME 候选框锚点（物理像素 x,y,w,h）：Go 侧在输入框 focus 时下发 caret
    /// 矩形。窗口未创建时先缓存，resumed / ABI 调用时应用到 winit。
    ime_cursor: Arc<Mutex<(f32, f32, f32, f32)>>,
    /// winit 窗口共享槽：resumed 创建后填充；pump Exit 清空（与 renderer 槽同契约）。
    #[cfg(not(target_os = "android"))]
    window: Arc<Mutex<Option<Arc<Window>>>>,
    /// Android：无 winit 窗口（ANativeWindow 经 android_abi 注入），恒空槽。
    #[cfg(target_os = "android")]
    window: Arc<Mutex<Option<()>>>,
    /// 事件循环实例（gx_window_new 创建；pump 返回 Exit 后丢弃）。
    #[cfg(not(target_os = "android"))]
    el: Mutex<Option<EventLoop<GxEvent>>>,
    /// 跨 pump 持久的 winit 应用状态（窗口句柄 / 修饰键 / 首帧探针等）。
    #[cfg(not(target_os = "android"))]
    app: Mutex<Option<WinitApp>>,
}

unsafe impl Send for Backend {}
unsafe impl Sync for Backend {}

/// platform 模块的窗口访问桥：把 C handle 还原成 Backend，取出当前 winit 窗口
/// 交给闭包。窗口尚未创建（首帧 pump 前）/已关闭时传 None。
/// 仅桌面端可用；Android 无 winit 窗口。
#[cfg(not(target_os = "android"))]
pub(crate) fn with_active_window<R>(handle: *mut c_void, f: impl FnOnce(Option<&Arc<Window>>) -> R) -> R {
    if handle.is_null() {
        return f(None);
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let guard = backend.window.lock().unwrap();
    f(guard.as_ref())
}

#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_new(width: c_int, height: c_int, title: *const c_char) -> *mut c_void {ffi_guard!(std::ptr::null_mut(), {
    gx_window_new_ex(width, height, title, -1, 0, 0, 0.0, 1)
})}

unsafe fn cstr(s: *const c_char) -> String {
    if s.is_null() {
        return String::new();
    }
    std::ffi::CStr::from_ptr(s).to_string_lossy().into_owned()
}

/// 窗口后端构造的内部统一实现。cpu_mode=true 走 CPUI + softbuffer 上屏，
/// 不创建 wgpu surface、不启动 present 线程；其余窗口/事件/平台能力完全共用。
#[cfg(not(target_os = "android"))]
fn new_backend_impl(
    cpu_mode: bool,
    width: c_int,
    height: c_int,
    title: *const c_char,
    decorated: c_int,
    transparent: c_int,
    always_on_top: c_int,
    opacity: f32,
    visible: c_int,
) -> *mut c_void {
    let title_str = unsafe { cstr(title) };
    // 事件循环在创建时建立（P4 目标态：gx_window_new 创建、gx_window_pump 泵），
    // proxy 注入提前到创建期——draw/close 从第一帧起即可跨线程唤醒。
    let el = new_event_loop();
    let proxy = el.create_proxy();
    let backend = Backend {
        cpu_mode,
        renderer: Arc::new(Mutex::new(None)),
        hub: PresentHub::new(),
        vsync: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        passthrough: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        ime_allowed: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        ime_cursor: Arc::new(Mutex::new((0.0, 0.0, 0.0, 0.0))),
        window: Arc::new(Mutex::new(None)),
        queue: Arc::new(Mutex::new(FrameQueue::new())),
        cb: Arc::new(Mutex::new(None)),
        cb_ctx: Arc::new(Mutex::new(std::ptr::null_mut())),
        width: width.max(1) as u32,
        height: height.max(1) as u32,
        title: title_str,
        style: WindowStyle {
            decorated,
            transparent: transparent != 0,
            always_on_top: always_on_top != 0,
            opacity,
            visible: visible != 0,
        },
        el: Mutex::new(Some(el)),
        app: Mutex::new(None),
    };
    {
        let mut q = backend.queue.lock().unwrap();
        q.proxy = Some(proxy);
        if !q.pending.is_empty() {
            q.wake(GxEvent::Wake);
        }
    }
    // Arc::into_raw：handle 是一份强引用的原始指针。pump 期间借用（不改计数），
    // destroy 时 Arc::from_raw 释放。close 不释放，避免 pump 仍在使用时 UAF。
    Arc::into_raw(Arc::new(backend)) as *mut c_void
}

/// 扩展版窗口创建：携带无边框/透明/置顶/不透明度/初始可见性配置。
/// 布尔参数为 0/1；decorated 为 -1(默认)/0/1；opacity<=0 或 >1 表示不设置；
/// visible=0 以隐藏状态创建（预热待命窗口），之后经 gx_window_ctl_set_visible 显示。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_new_ex(
    width: c_int,
    height: c_int,
    title: *const c_char,
    decorated: c_int,
    transparent: c_int,
    always_on_top: c_int,
    opacity: f32,
    visible: c_int,
) -> *mut c_void {ffi_guard!(std::ptr::null_mut(), {
    new_backend_impl(false, width, height, title, decorated, transparent, always_on_top, opacity, visible)
})}

/// CPUI 窗口创建：与 gx_window_new_ex 同签名，但渲染走 CPUI + softbuffer 纯 CPU 上屏。
/// 复用同一套窗口/事件/输入/平台/诊断链路，仅上屏末端不同。
/// 仅在 feature "cpui" 下编译（依赖独立仓 gox-render-cpu + softbuffer）。
#[cfg(all(feature = "cpui", not(target_os = "android")))]
#[no_mangle]
pub extern "C" fn gx_window_new_cpui(
    width: c_int,
    height: c_int,
    title: *const c_char,
    decorated: c_int,
    transparent: c_int,
    always_on_top: c_int,
    opacity: f32,
    visible: c_int,
) -> *mut c_void {ffi_guard!(std::ptr::null_mut(), {
    new_backend_impl(true, width, height, title, decorated, transparent, always_on_top, opacity, visible)
})}

/// 传入二进制帧。一次 memcpy 入 FIFO 队列，并唤醒事件循环请求重绘。
/// 返回 0=ok, 1=参数错, 2=窗口已请求关闭（调用方应停止提交）。
///
/// 队列保序（评审 P0）：每帧都入队，redraw 时 drain 全部按序 apply。这样即便
/// Go Host 连续提交多个增量帧、事件循环尚未消费，也不会因单槽覆盖丢失中间帧。
#[no_mangle]
pub extern "C" fn gx_window_draw(handle: *mut c_void, buf: *const c_uchar, len: c_int) -> c_int {ffi_guard!(-1, {
    if handle.is_null() || buf.is_null() || len <= 0 {
        return 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let owned = slice.to_vec(); // 唯一一次拷贝
    let backend = unsafe { &*(handle as *const Backend) };
    // 节流门（P4.6 present 线程化）：渲染线程仍有未上屏帧时等待其 present
    // 完成——UI 线程节奏与屏幕刷新率对齐（真机 Fifo 下即 vsync），而等待期间
    // 事件循环与其它窗口的 pump 均已在本轮 Host 迭代中完成，互不拖累。
    // 100ms 超时兜底：渲染线程异常时绝不永久阻塞宿主主循环。
    backend.hub.wait_present_idle();
    let mut q = backend.queue.lock().unwrap();
    if q.shutdown {
        return 2;
    }
    q.enqueue(owned);
    q.wake(GxEvent::Wake); // 合并 wake，避免高频帧堆积
    0
})}

/// 帧队列诊断指标（评审 P1）：写入 out[0..5] =
/// [submitted, applied, peak_pending, overload_events, max_latency_ms]。
/// out 必须指向至少 5 个 u64 的可写内存。返回 0 表示成功。
#[no_mangle]
pub extern "C" fn gx_window_frame_stats(handle: *mut c_void, out: *mut u64) -> c_int {ffi_guard!(-1, {
    if handle.is_null() || out.is_null() {
        return 1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let q = backend.queue.lock().unwrap();
    let s = q.stats();
    unsafe {
        for (i, v) in s.iter().enumerate() {
            *out.add(i) = *v;
        }
    }
    0
})}

/// 过载恢复查询（BACKEND_ARCHITECTURE_V2 §六.2）：队列过载背压丢弃未消费帧后
/// 返回 1（读后清零），Go Host 收到 1 后下一帧必须以 FullSync（全量 Root）重建
/// Rust 镜像。无过载返回 0。
#[no_mangle]
pub extern "C" fn gx_window_take_fullsync(handle: *mut c_void) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return -1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let mut q = backend.queue.lock().unwrap();
    if q.take_fullsync() {
        1
    } else {
        0
    }
})}

#[no_mangle]
pub extern "C" fn gx_window_set_event_cb(handle: *mut c_void, cb: EventCallback, ctx: *mut c_void) {ffi_guard!({
    if handle.is_null() {
        return;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    *backend.cb.lock().unwrap() = cb;
    *backend.cb_ctx.lock().unwrap() = ctx;
})}

#[cfg(not(target_os = "android"))]
/// 构造 winit 应用状态（跨 pump 持久；首次 pump 时创建）。
/// 启动时间探针：仅当 GX_STARTUP_PROBE 设置时开启，默认零开销。
/// CPUI 模式：把一帧 GpuFrame + TextSpec 用 CPUI 光栅化后直写 softbuffer 窗口。
/// snapshot 像素为 0xAARRGGBB，softbuffer 的 &mut [u32] 亦为 0xAARRGGBB，直接拷贝。
#[cfg(all(feature = "cpui", not(target_os = "android")))]
fn render_cpu_to_softbuffer(
    cpu: &mut gox_render_cpu::CpuRenderer,
    surface: &mut softbuffer::Surface<Arc<Window>, Arc<Window>>,
    frame: &gx_gpu::GpuFrame,
    specs: &[gox_render_cpu::TextSpec],
    w: u32,
    h: u32,
) {
    use std::num::NonZeroU32;
    let (w, h) = (w.max(1), h.max(1));
    let (nw, nh) = match (NonZeroU32::new(w), NonZeroU32::new(h)) {
        (Some(a), Some(b)) => (a, b),
        _ => return,
    };
    if let Err(e) = surface.resize(nw, nh) {
        eprintln!("[rust-backend] softbuffer resize: {e}");
        return;
    }
    if let Some(snap) = cpu.render_with_text(frame, specs) {
        let Ok(mut buf) = surface.buffer_mut() else { return; };
        let n = (w as usize) * (h as usize);
        let copy = snap.pixels.len().min(n);
        buf[..copy].copy_from_slice(&snap.pixels[..copy]);
        if let Err(e) = buf.present() {
            eprintln!("[rust-backend] softbuffer present: {e}");
        }
    }
}

#[cfg(not(target_os = "android"))]
fn winit_app_for(backend: &Backend) -> WinitApp {
    WinitApp {
        state: backend.renderer.clone(),
        hub: backend.hub.clone(),
        width: backend.width,
        height: backend.height,
        title: backend.title.clone(),
        style: backend.style,
        queue: backend.queue.clone(),
        cb: backend.cb.clone(),
        cb_ctx: backend.cb_ctx.clone(),
        probe: std::env::var_os("GX_STARTUP_PROBE").is_some(),
        t_run_start: Some(std::time::Instant::now()),
        t_resumed_done: None,
        first_frame_done: false,
        window: None,
        modifiers: winit::keyboard::ModifiersState::empty(),
        pending_focus: false,
        hover_cursor: String::new(),
        vsync: backend.vsync.clone(),
        passthrough: backend.passthrough.clone(),
        ime_allowed: backend.ime_allowed.clone(),
        ime_cursor: backend.ime_cursor.clone(),
        drag_machine: drag::DragMachine::new(4.0),
        gesture_machine: gesture::GestureMachine::new(),
        text_input: text_input::TextInputAdapter::new(),
        win_slot: backend.window.clone(),
        cpu_mode: backend.cpu_mode,
        #[cfg(feature = "cpui")]
        cpu_renderer: None,
        #[cfg(feature = "cpui")]
        soft_surface: None,
        #[cfg(feature = "cpui")]
        soft_context: None,
    }
}

/// 非阻塞泵一轮 winit 事件（P4 目标态：Host 主循环逐轮驱动，ui-loop-p4 文档 §5.2）。
///
/// 返回 1=继续（正常，宿主下一轮再泵）；0=事件循环已退出（用户点了关闭按钮 /
/// gx_window_close 请求退出）——宿主应停止泵并走关闭流程；2=参数错/内部错误。
///
/// 实现用 winit 的 pump_events 嵌入 API（timeout=Some(ZERO)，绝不阻塞宿主循环）；
/// 应用状态跨 pump 持久化在 Backend.app（窗口句柄/修饰键等）。pump 返回 Exit 时
/// 清空渲染器槽（surface/设备与事件循环同生命周期）并丢弃事件循环与应用状态。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_pump(handle: *mut c_void) -> c_int {
    if handle.is_null() {
        return 2;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let mut el_slot = backend.el.lock().unwrap();
    let Some(mut el) = el_slot.take() else {
        return 1; // 已退出（重复 pump）：宿主按 ShouldClose 处理
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut app_slot = backend.app.lock().unwrap();
        let mut app = app_slot.take().unwrap_or_else(|| winit_app_for(backend));
        let status = el.pump_app_events(Some(std::time::Duration::ZERO), &mut app);
        match status {
            winit::platform::pump_events::PumpStatus::Continue => {
                // pump 模式重绘链修复：RedrawRequested 处理期间发出的
                // request_redraw 会在本次 pump 的重绘标记清理阶段被清掉，下一轮
                // pump 无人兑现——重绘链断裂，播放/动画被量化到事件驱动节奏
                // （实测视频帧间隔被 videotime 事件的 250ms 量化，等效 4fps，
                // 用户看到「播一秒冻一秒」）。这里在每次 pump 返回前对仍需连续
                // 重绘的窗口补发一次请求，保证下一轮 pump 必然兑现一帧；
                // 静止场景 needs_continuous_redraw=false，不产生空转。
                let need_continuous = app
                    .state
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|r| r.needs_continuous_redraw())
                    .unwrap_or(false);
                if need_continuous {
                    if let Some(w) = app.win_slot.lock().unwrap().as_ref() {
                        w.request_redraw();
                    }
                }
                *app_slot = Some(app);
                1
            }
            winit::platform::pump_events::PumpStatus::Exit(_) => {
                // pump 退出即停渲染线程并清空渲染器槽：Renderer 的设备与事件
                // 循环同生命周期，事件循环外不得再经 debug/时钟 ABI 访问
                // （评审 P0 契约）；渲染线程随 Shutdown 消息有序退出。
                backend.hub.shutdown();
                *app.state.lock().unwrap() = None;
                // 窗口槽同契约清空：穿透等 C ABI 在泵外不得再访问 winit 窗口。
                *app.win_slot.lock().unwrap() = None;
                0
            }
        }
    }));
    match result {
        Ok(code) => {
            if code == 1 {
                *el_slot = Some(el);
            }
            code
        }
        Err(_) => 2, // pump panic：宿主归因熔断该窗口
    }
}

#[cfg(not(target_os = "android"))]
/// 构造事件循环。Linux 下事件循环跑在 Go goroutine 经 cgo 进入的线程（非主线程），
/// 必须显式开启 any_thread；X11/Wayland 两条后端都要开，避免运行环境选 Wayland 时踩坑。
fn new_event_loop() -> EventLoop<GxEvent> {
    #[cfg(target_os = "linux")]
    {
        use winit::event_loop::EventLoopBuilder;
        use winit::platform::wayland::EventLoopBuilderExtWayland;
        use winit::platform::x11::EventLoopBuilderExtX11;
        let mut builder: EventLoopBuilder<GxEvent> = EventLoop::<GxEvent>::with_user_event();
        // 两条后端都开，完全限定调用避免 with_any_thread 歧义。
        EventLoopBuilderExtX11::with_any_thread(&mut builder, true);
        EventLoopBuilderExtWayland::with_any_thread(&mut builder, true);
        return builder.build().expect("event loop");
    }
    #[cfg(not(target_os = "linux"))]
    {
        return EventLoop::<GxEvent>::with_user_event()
            .build()
            .expect("event loop");
    }
}

#[cfg(not(target_os = "android"))]
struct WinitApp {
    /// 共享渲染器槽：pump 期间经 Mutex 访问；Backend 的 debug/时钟 ABI
    /// 在泵运行期间经同一 Arc 读取（评审 P0 生命周期：pump Exit 后随槽释放）。
    state: Arc<Mutex<Option<Renderer>>>,
    /// present 独占槽（P4.6）：surface/present 归渲染线程，prepare 后经此提交。
    hub: Arc<PresentHub>,
    width: u32,
    height: u32,
    title: String,
    style: WindowStyle,
    queue: Arc<Mutex<FrameQueue>>,
    cb: Arc<Mutex<EventCallback>>,
    cb_ctx: Arc<Mutex<*mut c_void>>,
    // 启动探针状态（GX_STARTUP_PROBE 门控，默认 false/None）
    probe: bool,
    t_run_start: Option<std::time::Instant>,
    t_resumed_done: Option<std::time::Instant>,
    first_frame_done: bool,
    // 阶段 4 输入面：window 句柄（hover 消费 CSS cursor 切系统光标）与修饰键状态
    // （winit 在 KeyboardInput 前派发 ModifiersChanged，缓存供 key/pointer 事件携带）。
    window: Option<Arc<Window>>,
    modifiers: winit::keyboard::ModifiersState,
    /// 首帧补做 input focus 的意图标记（X11 无 WM 环境键盘可达性）。
    pending_focus: bool,
    hover_cursor: String,
    /// VSync 请求模式（P4.5 VSyncControl）：resumed 创建渲染器后据此应用。
    vsync: Arc<std::sync::atomic::AtomicU8>,
    /// 鼠标穿透模式（MousePassthrough）：0=关 1=整窗 2=区域级（帧后应用）。
    passthrough: Arc<std::sync::atomic::AtomicU8>,
    /// IME 允许标志与候选框锚点（与 Backend 共享）：resumed 创建窗口后应用。
    ime_allowed: Arc<std::sync::atomic::AtomicU8>,
    ime_cursor: Arc<Mutex<(f32, f32, f32, f32)>>,
    /// 原生拖拽手势状态机：把「按下→移动越阈值→松开」翻译成 HTML5 DnD 事件序列。
    drag_machine: drag::DragMachine,
    /// 长按 / 轻扫手势状态机：与拖拽并行消费同一 pointer 序列，
    /// 判「驻留超时」（长按）与「快速定向滑动」（轻扫），对齐 Apple 交互契约。
    gesture_machine: gesture::GestureMachine,
    /// 统一文本输入适配器（阶段 3）：IME/键盘事件经它产出语义命令 + 会话信封，
    /// 再转协议事件。仅建模与翻译，不持有权威文本、不实现编辑算法。
    text_input: text_input::TextInputAdapter,
    /// Backend 的窗口共享槽（Arc 克隆）：resumed 填充、Exit 清空，供 C ABI 访问。
    win_slot: Arc<Mutex<Option<Arc<Window>>>>,
    /// CPUI 渲染模式：true 时 resumed 用 softbuffer 而非 wgpu surface/present 线程。
    /// 仅 feature "cpui" 下可能为 true（gx_window_new_cpui 置位）；默认恒 false。
    cpu_mode: bool,
    /// CPUI 桥接渲染器（仅 cpu_mode）：把 GpuFrame+TextSpec 渲到 CPU 像素缓冲。
    #[cfg(feature = "cpui")]
    cpu_renderer: Option<gox_render_cpu::CpuRenderer>,
    /// softbuffer 呈现上下文（仅 cpu_mode）：纯 CPU 把像素写进 winit 窗口。
    #[cfg(feature = "cpui")]
    soft_surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    #[cfg(feature = "cpui")]
    soft_context: Option<softbuffer::Context<Arc<Window>>>,
}

#[cfg(not(target_os = "android"))]
impl winit::application::ApplicationHandler<GxEvent> for WinitApp {
    fn resumed(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        if self.state.lock().unwrap().is_some() {
            return;
        }
        let title = if self.title.is_empty() {
            "GX Rust Backend".to_string()
        } else {
            self.title.clone()
        };
        let mut attrs = Window::default_attributes()
            .with_inner_size(LogicalSize::new(self.width as f64, self.height as f64))
            .with_title(title)
            .with_resizable(false);
        // 外观：Decorated=nil(-1) 用默认；0 无边框；1 有边框。
        if self.style.decorated >= 0 {
            attrs = attrs.with_decorations(self.style.decorated != 0);
        }
        if self.style.transparent {
            attrs = attrs.with_transparent(true);
        }
        if self.style.always_on_top {
            attrs = attrs.with_window_level(winit::window::WindowLevel::AlwaysOnTop);
        }
        // 预热待命窗口：以隐藏状态创建（resumed 即建窗但不映射到屏幕），
        // 触发时经 gx_window_ctl_set_visible(true) 显示。
        if !self.style.visible {
            attrs = attrs.with_visible(false);
        }
        let window = Arc::new(el.create_window(attrs).expect("create window"));
        // Windows：任务栏/标题栏图标。winit 的窗口类硬编码 IDI_APPLICATION，
        // 任务栏按钮取窗口图标而非 exe 资源——必须显式 WM_SETICON。图标来自
        // exe 内嵌的 RT_GROUP_ICON 资源（vidpeek 构建用 rsrc -ico 嵌入，ID=1）。
        // 若资源不存在 LoadImage 返回 null，SendMessage 跳过，行为与旧版一致。
        #[cfg(windows)]
        {
            use std::ffi::c_void;
            #[link(name = "user32")]
            extern "system" {
                fn LoadImageW(
                    hinst: *mut c_void, name: *const u16, typ: u32,
                    cx: i32, cy: i32, fu: u32,
                ) -> *mut c_void;
                fn SendMessageW(hwnd: *mut c_void, msg: u32, wparam: usize, lparam: isize) -> isize;
                fn GetModuleHandleW(name: *const u16) -> *mut c_void;
                fn GetSystemMetrics(i: i32) -> i32;
            }
            const IMAGE_ICON: u32 = 1;
            const LR_DEFAULTSIZE: u32 = 0x40;
            const WM_SETICON: u32 = 0x80;
            const SM_CXSMICON: i32 = 49;
            const SM_CYSMICON: i32 = 50;
            if let Ok(h) = window.raw_window_handle() {
                if let raw_window_handle::RawWindowHandle::Win32(w) = h {
                    unsafe {
                        let hwnd = w.hwnd.get() as *mut c_void;
                        let hmod = GetModuleHandleW(std::ptr::null());
                        let id = 1usize as *const u16; // MAKEINTRESOURCEW(1)
                        let big = LoadImageW(hmod, id, IMAGE_ICON, 0, 0, LR_DEFAULTSIZE);
                        let small = LoadImageW(
                            hmod, id, IMAGE_ICON,
                            GetSystemMetrics(SM_CXSMICON),
                            GetSystemMetrics(SM_CYSMICON),
                            0,
                        );
                        if !big.is_null() {
                            SendMessageW(hwnd, WM_SETICON, 1, big as isize); // ICON_BIG
                        }
                        if !small.is_null() {
                            SendMessageW(hwnd, WM_SETICON, 0, small as isize); // ICON_SMALL
                        }
                    }
                }
            }
        }
        // P1-3：不再建窗即无条件开 IME。默认关，只有文本输入节点获焦、
        // Go 侧经 gx_window_set_ime_allowed(1) 才开启，避免画布/按钮焦点吞键。
        let ime_on = self.ime_allowed.load(std::sync::atomic::Ordering::Relaxed) != 0;
        window.set_ime_allowed(ime_on);
        if ime_on {
            let (x, y, w, h) = *self.ime_cursor.lock().unwrap();
            if w > 0.0 && h > 0.0 {
                window.set_ime_cursor_area(
                    winit::dpi::PhysicalPosition::new(x as f64, y as f64),
                    winit::dpi::PhysicalSize::new(w as f64, h as f64),
                );
            }
        }
        self.window = Some(window.clone());
        // opacity: winit 0.30 无跨平台窗口级 opacity API（各平台扩展不一），
        // 透明效果请用 with_transparent + 场景节点的半透明 bg；此处不设置。
        let _ = self.style.opacity;
        // CPU 模式用 OffscreenProvider 构造 Renderer：Renderer::new 仅在纯 CPU 下做
        // 场景解析（apply_frame/prepare），完全跳过 wgpu surface 创建——避免无 GPU /
        // Xvfb(llvmpipe surface formats 为空) 下创建 surface 崩溃。窗口像素交给 softbuffer。
        let provider: Arc<dyn crate::render::SurfaceProvider> = if self.cpu_mode {
            let dpr = window.scale_factor().max(0.01) as f32;
            Arc::new(crate::render::OffscreenProvider::new(self.width, self.height, dpr))
        } else {
            Arc::new(WinitSurface {
                window: window.clone(),
            })
        };
        *self.state.lock().unwrap() = Some(pollster::block_on(Renderer::new(provider)));
        #[cfg(feature = "cpui")]
        let cpu_setup_done = if self.cpu_mode {
            // CPUI 模式：不移交 wgpu surface、不启动 present 线程；改用 softbuffer
            // 在事件循环线程内把 CPU 像素直写窗口（纯 CPU 上屏，无 wgpu surface）。
            let ctx = softbuffer::Context::new(window.clone())
                .expect("softbuffer context");
            let surface = softbuffer::Surface::new(&ctx, window.clone())
                .expect("softbuffer surface");
            self.soft_context = Some(ctx);
            self.soft_surface = Some(surface);
            let (w, h) = (self.width.max(1), self.height.max(1));
            let renderer = gox_render_cpu::CpuRenderer::offscreen(w, h, 1.0, [11.0, 16.0, 32.0, 255.0])
                .expect("cpu renderer offscreen");
            self.cpu_renderer = Some(renderer);
            eprintln!("[rust-backend] CPUI mode: softbuffer 上屏 + CPUI 光栅（无 wgpu surface）");
            true
        } else {
            false
        };
        // 无 cpui feature 时 cpu_mode 恒 false（gx_window_new_cpui 不编译），恒走 wgpu 分支。
        #[cfg(not(feature = "cpui"))]
        let cpu_setup_done = false;
        if !cpu_setup_done {
            // P4.6 present 线程化：surface 从 Renderer 移交给 PresentHub 并启动
            // 渲染线程——get_current_texture 的 Fifo 背压阻塞从此只发生在渲染线程。
            let (surface, mut hub_cfg, modes) = {
                let mut slot = self.state.lock().unwrap();
                slot.as_mut()
                    .expect("renderer just created")
                    .take_surface_parts()
            };
            // VSyncControl：创建期把请求的 present 模式应用到 surface 配置
            // （gx_window_set_vsync 在首窗前调用的场景在这补上）。
            // 不支持的模式保持 Fifo 并记日志。
            {
                let m = vsync_mode(self.vsync.load(std::sync::atomic::Ordering::Relaxed));
                if m != wgpu::PresentMode::Fifo && !modes.contains(&m) {
                    eprintln!(
                        "[rust-backend] vsync mode {:?} unsupported, keep Fifo",
                        m
                    );
                } else {
                    hub_cfg.present_mode = m;
                }
            }
            start_present_thread(self.hub.clone(), self.state.clone(), surface, hub_cfg, modes);
        }
        // MousePassthrough：整窗级在创建期应用（gx_window_set_mouse_passthrough
        // 先于首窗 pump 调用的场景）；区域级等首帧 RedrawRequested 用内容矩形应用。
        // 失败只记日志，不阻断窗口创建。
        if self.passthrough.load(std::sync::atomic::Ordering::Relaxed) == 1 {
            if let Err(e) = crate::passthrough::set_mouse_passthrough(&window, true) {
                eprintln!("[rust-backend] mouse passthrough: {e}");
            }
        }
        // 窗口槽：debug/穿透等 C ABI 在泵运行期间经它访问窗口句柄。
        *self.win_slot.lock().unwrap() = Some(window.clone());
        // 首帧主动请求一次重绘：绘制首帧/应用 run 前已提交的帧。之后靠事件驱动。
        self.state
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .request_redraw();
        // 主动抢占 X input focus：无 WM 环境（Xvfb/最小化桌面）焦点为
        // PointerRoot，键盘事件不按指针位置分发到 winit 的 XI2 选择集，
        // 字符/快捷键全部丢失（GUI E2E 键盘链路断流根因）。GLFW 路径
        // 由库内部 SetInputFocus，winit 不会自动做。这里只标记意图——
        // resumed 时窗口尚未 map，XSetInputFocus 对未映射窗口是 no-op，
        // 真正调用推迟到首帧 RedrawRequested（见 window_event）。
        self.pending_focus = true;
        if self.probe {
            self.t_resumed_done = Some(std::time::Instant::now());
        }
    }

    /// 跨线程 wake：draw/close 经 EventLoopProxy 投递。
    fn user_event(&mut self, el: &winit::event_loop::ActiveEventLoop, event: GxEvent) {
        match event {
            GxEvent::Close => el.exit(),
            GxEvent::Wake => {
                // 清掉 wake_in_flight，允许后续 draw 再次投递（合并语义）。
                {
                    let mut q = self.queue.lock().unwrap();
                    q.wake_in_flight = false;
                }
                if let Some(renderer) = self.state.lock().unwrap().as_mut() {
                    renderer.request_redraw();
                }
            }
        }
    }

    fn window_event(
        &mut self,
        el: &winit::event_loop::ActiveEventLoop,
        _id: winit::window::WindowId,
        event: WindowEvent,
    ) {
        let mut renderer_slot = self.state.lock().unwrap();
        let Some(renderer) = renderer_slot.as_mut() else {
            return;
        };
        match event {
            WindowEvent::Resized(size) => {
                let (w, h) = (size.width.max(1), size.height.max(1));
                renderer.resize(w, h);
                // P4.6：surface 重配置在渲染线程执行（Renderer 不再持有 surface）。
                // 新尺寸经消息载荷带入 hub.config 真相源，避免跨线程写竞态。
                self.hub.request_reconfigure(w, h);
                renderer.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                // 首帧即窗口已 map：补做 X input focus（resumed 时窗口未映射，
                // winit focus_window 又只发 ICCCM _NET_ACTIVE_WINDOW 消息给
                // WM——无 WM 环境无人处理，键盘断流；这里直设 XSetInputFocus）。
                if self.pending_focus {
                    self.pending_focus = false;
                    if let Some(w) = self.window.as_ref() {
                        let r = crate::passthrough::set_input_focus(w);
                        if std::env::var_os("GX_FOCUS_DEBUG").is_some() {
                            eprintln!("[rust-backend] set_input_focus -> {r:?} mapped={:?} size={:?}", w.is_visible(), w.inner_size());
                        }
                    }
                }
                // 排空 FIFO 队列，按顺序 apply 每一帧（评审 P0：增量不丢）。
                // 若队列积压很多（事件循环落后于提交速率），逐帧 apply 会把镜像追到最新；
                // 每帧都成功时 applied 递增，任一增量因无基线失败会由 Go 侧全量重发兜底。
                let batch: Vec<Vec<u8>> = {
                    let mut q = self.queue.lock().unwrap();
                    q.drain_all()
                };
                for buf in &batch {
                    if renderer.apply_frame(buf) {
                        self.queue.lock().unwrap().applied += 1;
                    }
                }
                // 区域级鼠标穿透：随帧更新输入形状（内容矩形变更时才调 XShape；
                // 缓存在渲染器，模式切换经 gx_window_set_mouse_passthrough 清）。
                if self.passthrough.load(std::sync::atomic::Ordering::Relaxed) == 2 {
                    if let Some(w) = self.window.as_ref() {
                        let scale = w.scale_factor() as f32;
                        if let Some(rects) = renderer.take_region_rects(scale) {
                            if std::env::var_os("GX_PT_DEBUG").is_some() {
                                let sizes: Vec<String> = rects
                                    .iter()
                                    .map(|r| format!("{}x{}@{},{}", r.w, r.h, r.x, r.y))
                                    .collect();
                                eprintln!(
                                    "[rust-backend] region rects n={} scale={}: {}",
                                    rects.len(),
                                    scale,
                                    sizes.join(", ")
                                );
                            }
                            if let Err(e) = crate::passthrough::apply_input_shape(w, &rects) {
                                eprintln!("[rust-backend] mouse passthrough(region): {e}");
                            }
                        }
                    }
                }
                // 滚动惯性：每帧推进物理滑行 + 橡皮筋回弹，写回 scroll-top。
                // 必须在 prepare 之前，使本帧布局/绘制使用最新滚动位置。
                if renderer.tick_scroll() {
                    renderer.request_redraw();
                }
                // 长按判定：驻留超过阈值时回投 onLongPress（Armed 状态外为空操作）。
                {
                    let gsigs = self.gesture_machine.tick(gesture_now_ms());
                    if !gsigs.is_empty() {
                        let (gx, gy) = renderer.cursor();
                        fire_gesture_signals(&self.cb, &self.cb_ctx, gsigs, gx, gy);
                    }
                }
                let t_pre_render = if self.probe {
                    Some(std::time::Instant::now())
                } else {
                    None
                };
                // P4.6 present 线程化（GPU）/ softbuffer 直写（CPUI）：
                // prepare（CPU 布局/文本/GpuFrame）在事件循环线程完成。
                #[cfg(feature = "cpui")]
                let cpu_done = if self.cpu_mode {
                    if let Some((frame, _gpu_text)) = renderer.prepare() {
                        let specs = renderer.cpu_text_specs();
                        let (w, h) = (frame.w, frame.h);
                        // 临时移出 self 字段，避免与 renderer(MutexGuard) 借用冲突。
                        let mut cpu_r = self.cpu_renderer.take();
                        let mut soft_s = self.soft_surface.take();
                        if let (Some(cr), Some(ss)) = (cpu_r.as_mut(), soft_s.as_mut()) {
                            // 尺寸变化时重建 CPU 画布（resize 场景）。
                            render_cpu_to_softbuffer(cr, ss, &frame, &specs, w, h);
                        }
                        self.cpu_renderer = cpu_r;
                        self.soft_surface = soft_s;
                    }
                    true
                } else {
                    false
                };
                #[cfg(not(feature = "cpui"))]
                let cpu_done = false;
                if !cpu_done {
                    if let Some((frame, text)) = renderer.prepare() {
                        self.hub.submit(frame, text);
                    }
                }
                // 回流实测尺寸：把本帧布局结果经事件回调送回 Host，供虚拟列表按
                // node_id 订阅并修正 offsets/锚定。text 承载紧凑 JSON 数组。
                let measured = renderer.take_measured();
                if !measured.is_empty() {
                    // JSON 边界保持 [["<nid十进制>", w, h], ...]——Go publishMeasuredWire
                    // 按 r[0].(string) 解析后 gxscene.ParseNodeID 还原，宿主零改动。
                    let rows: Vec<Vec<serde_json::Value>> = measured
                        .iter()
                        .map(|(nid, w, h)| {
                            vec![
                                serde_json::Value::String(nid.to_string()),
                                serde_json::json!(w),
                                serde_json::json!(h),
                            ]
                        })
                        .collect();
                    let ev = protocol::InputEvent {
                        kind: "measured".into(),
                        node_id: String::new(),
                        event: String::new(),
                        text: serde_json::to_string(&rows).unwrap_or_default(),
                        x: 0.0,
                        y: 0.0,
                        mods: String::new(),
                        ..Default::default()
                    };
                    fire(&self.cb, &self.cb_ctx, &ev.to_json());
                }
                // 动画事件（transition*/animation*）：Animator 每帧采样产出，经事件
                // 回调回投 Host，由 scene.DispatchBubble 派发到 on* handler。
                for ae in renderer.take_anim_events() {
                    let ev = if ae.kind == "animation" {
                        protocol::InputEvent::animation(
                            &ae.node_id, ae.native, &ae.name, ae.elapsed, &ae.pseudo,
                        )
                    } else {
                        protocol::InputEvent::transition(
                            &ae.node_id, ae.native, &ae.property, ae.elapsed, &ae.pseudo,
                        )
                    };
                    fire(&self.cb, &self.cb_ctx, &ev.to_json());
                }
                // video 事件（state/meta/time）：解码线程产出，经事件回调回传 Host。
                for ve in video::take_events() {
                    let ev = protocol::InputEvent {
                        kind: ve.kind,
                        node_id: ve.node_id,
                        event: String::new(),
                        text: ve.text,
                        x: 0.0,
                        y: 0.0,
                        mods: String::new(),
                        ..Default::default()
                    };
                    fire(&self.cb, &self.cb_ctx, &ev.to_json());
                }
                // audio 事件（state/meta/time）：播放器线程产出，同构回传 Host。
                for ae in audio::take_events() {
                    let ev = protocol::InputEvent {
                        kind: ae.kind,
                        node_id: ae.node_id,
                        event: String::new(),
                        text: ae.text,
                        x: 0.0,
                        y: 0.0,
                        mods: String::new(),
                        ..Default::default()
                    };
                    fire(&self.cb, &self.cb_ctx, &ev.to_json());
                }
                if self.probe && !self.first_frame_done {
                    self.first_frame_done = true;
                    let t_first = std::time::Instant::now();
                    let ms = |a: std::time::Instant, b: std::time::Instant| -> f64 {
                        b.duration_since(a).as_secs_f64() * 1000.0
                    };
                    let run_start = self.t_run_start.unwrap_or(t_first);
                    let resumed = self.t_resumed_done.unwrap_or(t_first);
                    let new_ms = ms(run_start, resumed); // event loop + wgpu 设备 + 字体系统初始化
                    let frame_ms = t_pre_render.map(|t| ms(t, t_first)).unwrap_or(0.0); // 首帧布局+光栅化
                    let text = format!("init_ms={:.3};first_frame_ms={:.3}", new_ms, frame_ms);
                    let ev = protocol::InputEvent {
                        kind: "startup_first_frame".into(),
                        node_id: String::new(),
                        event: String::new(),
                        text,
                        x: 0.0,
                        y: 0.0,
                        mods: String::new(),
                        ..Default::default()
                    };
                    fire(&self.cb, &self.cb_ctx, &ev.to_json());
                }
                // 按需重绘（评审 P1）：只有仍有动画/视频/滚动条过渡时才请求下一帧；
                // 静止场景停止 request_redraw，避免空转占用 CPU/GPU。新帧到达时由
                // gx_window_draw 经 proxy 发 Wake 重新驱动一次重绘。
                if renderer.needs_continuous_redraw() {
                    renderer.request_redraw();
                }
            }
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::ModifiersChanged(m) => {
                // winit 保证在 KeyboardInput 前派发；缓存供 key/pointer 事件携带。
                self.modifiers = m.state();
            }
            WindowEvent::CursorMoved { position, .. } => {
                // winit 0.30 的 CursorMoved.position 是 PhysicalPosition（物理像素），
                // 而布局 / 命中框都在逻辑坐标（CSS px），绘制端经 f.scale(scale) 放大
                // 到物理。命中前必须按同一倍率做逆变换（物理→逻辑），否则高 DPI 屏
                // （scale>1）上物理坐标被当成逻辑坐标，命中框整体偏小：点 Run 命中到
                // 偏右下的别的节点，下拉菜单就弹在错误位置。scale=1 时纯 no-op。
                let scale = renderer.scale();
                let (x, y) = physical_to_logical(position.x, position.y, scale);
                renderer.set_cursor(x, y);
                // 原始指针移动事件（翻译层消费：分隔条拖拽 / 左键按住扩展选区）。
                // 坐标统一为逻辑空间，与 DebugAllBoxes 命中框同口径。
                let mods = mods_str(self.modifiers);
                let (hit_nid, char_index, hit_owner) = renderer
                    .hit_char_index(x, y)
                    .map(|(nid, c, owner)| (nid.to_string(), c, owner.to_string()))
                    .unwrap_or((String::new(), -1, String::new()));
                // 容器命中：文字尾部空白处字级命中会失败，但点仍在 Input 容器矩形内。
                // 带上容器 id + 相对左缘 x，供 core 走几何列定位（拖拽扩展到边界）。
                let (hit_input_id, hit_input_x) = renderer
                    .hit_input_rect(x, y)
                    .map(|(id, _, lx)| (id.to_string(), lx))
                    .unwrap_or((String::new(), -1.0));
                fire(
                    &self.cb,
                    &self.cb_ctx,
                    &input_json_pointer(
                        "pointer_move", x, y, &mods, char_index, &hit_nid, &hit_owner,
                        &hit_input_id, hit_input_x,
                    ),
                );
                // 伪状态 hover：命中节点变化时才 request_redraw（边沿检测，避免每帧重绘）。
                let hit = renderer.hit_node_id(x, y);
                // 读取旧 hover 节点，命中变化时回投 mouse_leave/mouse_enter 事件，
                // 让 Tooltip 等依赖 onMouseEnter/onMouseLeave 的组件被真实鼠标触发。
                // 伪状态（&:hover）只负责重绘，不派发业务事件，两者互补。
                let prev_hover = renderer.hovered_id();
                // hover 消费 CSS cursor 属性切系统光标（边沿：形状变化才 set）。
                // 先取形状再交出 hit 所有权（set_hover 需要 Option<String> 值）。
                let shape = hit
                    .as_deref()
                    .and_then(|id| renderer.node_cursor(id))
                    .unwrap_or_default();
                if renderer.set_hover(hit.clone()) {
                    renderer.request_redraw();
                    // 离开旧节点 → onMouseLeave；进入新节点 → onMouseEnter。
                    // event 字段填 on* 原名（Go 接入层直接取用），node_id 带命中节点。
                    if let Some(old) = prev_hover.as_deref() {
                        if Some(old) != hit.as_deref() {
                            fire(
                                &self.cb,
                                &self.cb_ctx,
                                &input_json("mouse_leave", old, "onMouseLeave", "", x, y, &mods),
                            );
                        }
                    }
                    if let Some(new) = hit.as_deref() {
                        fire(
                            &self.cb,
                            &self.cb_ctx,
                            &input_json("mouse_enter", new, "onMouseEnter", "", x, y, &mods),
                        );
                    }
                }
                if let Some(w) = &self.window {
                    if shape != self.hover_cursor {
                        self.hover_cursor = shape.clone();
                        w.set_cursor(cursor_icon_for(&shape));
                    }
                }
                // 原生拖拽手势：左键按住越过阈值后回投 dragstart，随后每帧 dragover。
                // 目标节点取当前命中（与 hover 同一命中结果），供业务在 onDragOver 高亮放置位。
                // 长按/轻扫手势：更新末位置（swipe 在抬起时判方向）。
                // 已进入拖拽则不更新，避免拖拽同时触发轻扫。
                if !self.drag_machine.is_dragging() {
                    self.gesture_machine.pointer_move(x, y);
                }
                let drag_target = hit.clone().unwrap_or_default();
                let sigs = self.drag_machine.pointer_move(x, y, &drag_target);
                if !sigs.is_empty() {
                    // 拖拽一旦启动，取消长按/轻扫判定（两者互斥）。
                    self.gesture_machine.cancel();
                    // 拖拽期间光标切为抓取态，松手后由 active/hover 复位。
                    if let Some(w) = &self.window {
                        w.set_cursor(winit::window::CursorIcon::Grabbing);
                    }
                    fire_drag_signals(&self.cb, &self.cb_ctx, sigs, x, y);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // 滚轮：统一归一为"行数"（LineDelta 原样；PixelDelta 按行高 20px 折算）。
                // winit 约定 y 正=向上滚；翻译层自行取负转"向下为正"。
                let scale = renderer.scale().max(0.01);
                let (dx, dy) = match delta {
                    // 行增量是抽象行数，与 DPI 无关，原样透传。
                    winit::event::MouseScrollDelta::LineDelta(x, y) => (x, y),
                    // 像素增量是物理像素：先除 scale 转逻辑像素，再按行高折算，
                    // 保证高 DPI 下滚动速度与 scale=1 一致（否则 150% 屏滚得飞快）。
                    winit::event::MouseScrollDelta::PixelDelta(pos) => {
                        (pos.x as f32 / scale / 20.0, pos.y as f32 / scale / 20.0)
                    }
                };
                // 滚动路由（同 web 端浏览器职责）：光标下 overflow 容器由渲染端
                // 自治（镜像树补丁 + 重绘）；编辑器区 / 无容器 → 回传翻译层
                // （playground：EditorScrollLines 信号驱动编辑器虚拟滚动）。
                let (cx, cy) = renderer.cursor();
                // 回传给 Go 的 wheel 事件保持原样 dy，翻译层自己取负转向下为正。
                let handled = renderer.scroll_container_at(cx, cy, wheel_to_scroll_delta(dy));
                if !handled {
                    fire(
                        &self.cb,
                        &self.cb_ctx,
                        &input_json("wheel", "", "", "", dx, dy, ""),
                    );
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = renderer.cursor();
                let mods = mods_str(self.modifiers);
                // 字级命中：用渲染层 cluster 表算出点击落在文本第几个 rune（行内列），
                // 同时带回命中的文本节点 nid，供 core 反查目标 Input 实例（跨框定位）。
                let (hit_nid, char_index, hit_owner) = renderer
                    .hit_char_index(x, y)
                    .map(|(nid, c, owner)| (nid.to_string(), c, owner.to_string()))
                    .unwrap_or((String::new(), -1, String::new()));
                // 容器命中：文字尾部空白处字级命中失败，但点仍在 Input 容器矩形内。
                // 带上容器 id + 相对左缘 x，供 core 走几何列把光标定位到边界。
                let (hit_input_id, hit_input_x) = renderer
                    .hit_input_rect(x, y)
                    .map(|(id, _, lx)| (id.to_string(), lx))
                    .unwrap_or((String::new(), -1.0));
                // 原始按下事件（翻译层消费：选区起点 / 分隔条拖拽起点 / 多击计数）。
                fire(
                    &self.cb,
                    &self.cb_ctx,
                    &input_json_pointer(
                        "pointer_down", x, y, &mods, char_index, &hit_nid, &hit_owner,
                        &hit_input_id, hit_input_x,
                    ),
                );
                // active 伪状态：按下命中的节点进入 active（active 优先于 hover）。
                let hit = renderer.hit_node_id(x, y);
                if renderer.set_active(hit) {
                    renderer.request_redraw();
                }
                // focus 伪状态：点击输入框 → 该节点聚焦；点击其他区域 → 失焦（同浏览器）。
                // 这与 host 侧 Input 的 focusToken signal 互补：后者驱动 IME/光标，
                // 这里驱动 & 选择器的视觉样式；点击场景下两者指向同一节点。
                // 边沿检测：仅焦点变化才重绘。
                let input_ev = renderer.hit_input(x, y);
                let focus_id = input_ev.as_ref().map(|e| e.node_id.clone());
                if renderer.set_focused(focus_id) {
                    renderer.request_redraw();
                }
                if let Some(mut ev) = renderer.hit_click(x, y) {
                    ev.mods = mods;
                    fire(&self.cb, &self.cb_ctx, &ev.to_json());
                } else if let Some(mut ev) = input_ev {
                    ev.mods = mods;
                    fire(&self.cb, &self.cb_ctx, &ev.to_json());
                }
                // 原生拖拽：记录按下起点与命中节点（仅按住时有效；未越过阈值不改变点击语义）。
                let drag_src = renderer.hit_node_id(x, y).unwrap_or_default();
                self.drag_machine.pointer_down(x, y, &drag_src);
                // 长按/轻扫手势：与拖拽并行记录同一次按下。时间基准用毫秒单调钟。
                let gesture_ms = gesture_now_ms();
                self.gesture_machine.pointer_down(x, y, &drag_src, gesture_ms);
            }
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => {
                let (x, y) = renderer.cursor();
                fire(
                    &self.cb,
                    &self.cb_ctx,
                    &input_json(
                        "pointer_up",
                        "",
                        "left",
                        "",
                        x,
                        y,
                        &mods_str(self.modifiers),
                    ),
                );
                // 松开：退出 active，回到仅 hover 状态。
                if renderer.set_active(None) {
                    renderer.request_redraw();
                }
                // 原生拖拽结束：越过阈值则回投 drop（命中目标）+ dragend（源），否则仅清理。
                // 原生拖拽结束。
                let drop_target = renderer.hit_node_id(x, y).unwrap_or_default();
                let was_dragging = self.drag_machine.is_dragging();
                let sigs = self.drag_machine.pointer_up(x, y, &drop_target);
                if !sigs.is_empty() {
                    if let Some(w) = &self.window {
                        w.set_cursor(cursor_icon_for(""));
                    }
                    fire_drag_signals(&self.cb, &self.cb_ctx, sigs, x, y);
                }
                // 长按/轻扫：拖拽进行中不判手势（由 cancel 已清），否则在抬起时判轻扫。
                if !was_dragging {
                    let gsigs = self.gesture_machine.pointer_up(x, y);
                    if !gsigs.is_empty() {
                        fire_gesture_signals(&self.cb, &self.cb_ctx, gsigs, x, y);
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                // 光标离开窗口：退出 hover（否则会停在最后的 hover 态）+ 恢复默认箭头。
                // 同时回投 mouse_leave，关闭仍在显示的 Tooltip。
                let prev_hover = renderer.hovered_id();
                if renderer.set_hover(None) {
                    renderer.request_redraw();
                    if let Some(old) = prev_hover.as_deref() {
                        fire(
                            &self.cb,
                            &self.cb_ctx,
                            &input_json("mouse_leave", old, "onMouseLeave", "", 0.0, 0.0, ""),
                        );
                    }
                }
                if let Some(w) = &self.window {
                    self.hover_cursor = String::new();
                    w.set_cursor(cursor_icon_for(""));
                }
            }
            WindowEvent::Ime(ime) => match ime {
                // 阶段 3：IME 会话开始。建会话（node_id 由 GoX 侧管理，wire 保持空串兼容），
                // 老 kind ime_enabled 继续 fire，Go 侧零改动。
                Ime::Enabled => {
                    self.text_input.on_focus("");
                    fire(&self.cb, &self.cb_ctx, ev_json("ime_enabled"));
                }
                // IME 关闭 = 会话结束，显式清掉可能残留的 preedit。
                Ime::Disabled => {
                    self.text_input.on_blur();
                    fire(&self.cb, &self.cb_ctx, ev_json("ime_disabled"));
                }
                Ime::Preedit(s, cursor) => {
                    // 平台兜底：跳过 Enabled 直接来 Preedit 时先建会话，避免丢事件。
                    self.text_input.ensure_session("");
                    if let Some(ev) = self.text_input.on_preedit(&s, cursor) {
                        // 字节光标（cursor）不再被 `_` 丢弃：经 to_wire 透传 sel_start/end。
                        let wire = text_input::to_wire(&ev, "ime_preedit");
                        fire(&self.cb, &self.cb_ctx, &wire.to_json());
                    }
                }
                Ime::Commit(s) => {
                    self.text_input.ensure_session("");
                    if let Some(ev) = self.text_input.on_commit(&s) {
                        // 整串一次成事件：s 不再被逐 rune break 丢字（Go 侧整串落地见阶段 6）。
                        let wire = text_input::to_wire(&ev, "ime_commit");
                        fire(&self.cb, &self.cb_ctx, &wire.to_json());
                    }
                }
            },
            WindowEvent::KeyboardInput {
                event:
                    winit::event::KeyEvent {
                        state: ElementState::Pressed,
                        logical_key,
                        repeat,
                        ..
                    },
                ..
            } => {
                // 原始按键事件（翻译层消费：方向键移动 / Home/End）。
                // repeat 用 event 字段区分 "down"/"repeat"；Up 不发（现有消费方都只关心按下）。
                let phase = if repeat { "repeat" } else { "down" };
                let mods = mods_str(self.modifiers);
                let key_label = key_name(&logical_key);
                fire(
                    &self.cb,
                    &self.cb_ctx,
                    &input_json("key", "", phase, &key_label, 0.0, 0.0, &mods),
                );

                // 阶段 4：键盘语义分类（纯函数，平台判定在此、语义在 text_input 内核）。
                let m = self.modifiers;
                let has_text = logical_key.to_text().is_some();
                let semantic = text_input::classify_key(
                    &key_label,
                    m.control_key(),
                    m.alt_key(),
                    m.super_key(),
                    has_text,
                    &mods,
                );
                match semantic {
                    Some(text_input::SemanticKey::Backspace) => {
                        // demo 依赖旧 kind "backspace"：仍发它，但经适配器附加会话信封。
                        self.text_input.ensure_session("");
                        if let Some(ev) = self.text_input.on_semantic_key(text_input::SemanticKey::Backspace) {
                            let wire = text_input::to_wire(&ev, "backspace");
                            fire(&self.cb, &self.cb_ctx, &wire.to_json());
                        }
                    }
                    Some(text_input::SemanticKey::Escape) => {
                        // BUG 修复：不再 el.exit() 硬编码关窗。Escape 是 UI 命令，交 Go 装配层决定
                        // （取消 composition / 清选择 / 关弹窗）。新 kind key_command，旧消费者忽略。
                        self.text_input.ensure_session("");
                        if let Some(ev) = self.text_input.on_semantic_key(text_input::SemanticKey::Escape) {
                            let wire = text_input::to_wire(&ev, "key_command");
                            fire(&self.cb, &self.cb_ctx, &wire.to_json());
                        }
                    }
                    Some(text_input::SemanticKey::Delete) => {
                        self.text_input.ensure_session("");
                        if let Some(ev) = self.text_input.on_semantic_key(text_input::SemanticKey::Delete) {
                            // 明确用 delete kind（与 backspace 对称）：to_wire 对 DeleteForward
                            // 会把 event 置空，若包成 key_command 会导致 Go 侧 Command 为空、
                            // applyKeyCommand 落到 default 而不删除。delete kind 直接命中
                            // ToTextCommand 的 case 与 ApplyTextCommand 的 CmdDelete。
                            let wire = text_input::to_wire(&ev, "delete");
                            fire(&self.cb, &self.cb_ctx, &wire.to_json());
                        }
                    }
                    Some(text_input::SemanticKey::KeyCommand { key, mods }) => {
                        // Ctrl+A/C/X/V/Z/Y：剪贴板相关（copy/cut/paste）由 Rust 读 OS 剪贴板填载荷。
                        self.text_input.ensure_session("");
                        if let Some(ev) = self.text_input.on_semantic_key(
                            text_input::SemanticKey::KeyCommand { key: key.clone(), mods: mods.clone() },
                        ) {
                            let mut wire = text_input::to_wire(&ev, "key_command");
                            if key == "paste" {
                                wire.clipboard_data = read_clipboard_text();
                            }
                            fire(&self.cb, &self.cb_ctx, &wire.to_json());
                        }
                    }
                    None => {
                        // 普通可打印字符（含 Ctrl 非快捷键组合）：维持现有 ime_commit 兼容通道。
                        if let Some(text) = logical_key.to_text() {
                            if !text.chars().any(|c| c.is_control()) {
                                let ev = protocol::InputEvent {
                                    kind: "ime_commit".into(),
                                    node_id: String::new(),
                                    event: String::new(),
                                    text: text.to_string(),
                                    x: 0.0,
                                    y: 0.0,
                                    mods: mods.clone(),
                                    ..Default::default()
                                };
                                fire(&self.cb, &self.cb_ctx, &ev.to_json());
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// winit 滚轮行数 dy → 渲染端自治滚动的 delta_px（向下滚为正）。
/// winit 约定 y 正=向上滚；scroll-top 增大=内容上移=看下方（见 paint.rs child_oy=y-scroll_top）。
/// 故必须取负：向下滚 dy<0 → delta>0 → scroll-top 增大。40 = 每行像素。
/// 回传给 Go 的 wheel 事件用原样 dy，翻译层自己处理符号，不走这里。
fn wheel_to_scroll_delta(dy: f32) -> f32 {
    -dy * 40.0
}

#[cfg(not(target_os = "android"))]
/// 构造原始输入事件 JSON（mods 为空时省略字段，保持事件体最小）。
fn input_json(
    kind: &str,
    node_id: &str,
    event: &str,
    text: &str,
    x: f32,
    y: f32,
    mods: &str,
) -> String {
    let ev = protocol::InputEvent {
        kind: kind.into(),
        node_id: node_id.into(),
        event: event.into(),
        text: text.into(),
        x,
        y,
        mods: mods.into(),
        ..Default::default()
    };
    ev.to_json()
}

/// 带字级命中的 pointer 事件：char_index 由渲染层 cluster 表二分得到，
/// hit_node_id 是命中的文本节点 nid（十进制），供 core 沿祖先链反查是哪个 Input
/// 实例，解决多输入框跨框错配。未命中文本时 char_index=-1、hit_node_id 为空。
#[inline]
fn input_json_pointer(
    kind: &str,
    x: f32,
    y: f32,
    mods: &str,
    char_index: i32,
    hit_node_id: &str,
    hit_owner_id: &str,
    hit_input_id: &str,
    hit_input_x: f32,
) -> String {
    let ev = protocol::InputEvent {
        kind: kind.into(),
        event: "left".into(),
        x,
        y,
        mods: mods.into(),
        char_index,
        hit_node_id: hit_node_id.into(),
        hit_owner_id: hit_owner_id.into(),
        hit_probe: true, // pointer_down/move 均做过字级命中探测（命中非 Input 时 core 不得回退焦点）
        hit_input_id: hit_input_id.into(),
        hit_input_x,
        ..Default::default()
    };
    ev.to_json()
}

#[cfg(not(target_os = "android"))]
/// 物理像素坐标 → 逻辑坐标（winit CursorMoved 的 PhysicalPosition 经此换算后
/// 才能与逻辑空间的命中框比对）。scale<=0 时钳到 1，避免除零/负倍率翻转坐标。
#[inline]
fn physical_to_logical(x: f64, y: f64, scale: f32) -> (f32, f32) {
    // scale 必须是有限正数：非有限/负值/近零一律回落到 1（no-op），
    // 否则负倍率会翻转坐标符号、近零会放大到溢出。
    let s = if scale.is_finite() && scale > 0.01 { scale } else { 1.0 };
    (x as f32 / s, y as f32 / s)
}

#[cfg(not(target_os = "android"))]
/// winit LogicalKey → 翻译层键名：Named 键给变体名（Left/Home/Backspace/Escape...），
/// 字符键给字符本身（"a"），识别不了给空串。
fn key_name(k: &Key) -> String {
    match k {
        Key::Named(n) => format!("{n:?}"),
        Key::Character(s) => s.to_string(),
        _ => String::new(),
    }
}

#[cfg(not(target_os = "android"))]
/// 修饰键固定顺序串（翻译层按 contains 判断）："ctrl+shift+alt+super"。
/// 自由函数而非方法：window_event 里 renderer 可变借用 self.state 期间，
/// 方法调用会触发整 self 借用冲突；ModifiersState 是 Copy，先复制再传值。
fn mods_str(m: winit::keyboard::ModifiersState) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(4);
    if m.control_key() {
        parts.push("ctrl");
    }
    if m.shift_key() {
        parts.push("shift");
    }
    if m.alt_key() {
        parts.push("alt");
    }
    if m.super_key() {
        parts.push("super");
    }
    parts.join("+")
}

#[cfg(not(target_os = "android"))]
/// CSS cursor 值 → winit 系统光标（与旧 skia glwindow 的 setHoverCursor 同一张映射）。
/// "default"/"auto"/空 → Arrow；未识别值（wait/progress/move）暂按箭头。
fn cursor_icon_for(shape: &str) -> winit::window::CursorIcon {
    use winit::window::CursorIcon;
    match shape.trim().to_ascii_lowercase().as_str() {
        "pointer" | "hand" => CursorIcon::Pointer,
        "text" => CursorIcon::Text,
        "crosshair" => CursorIcon::Crosshair,
        "ew-resize" | "col-resize" => CursorIcon::EwResize,
        "ns-resize" | "row-resize" => CursorIcon::NsResize,
        _ => CursorIcon::Default,
    }
}

fn ev_json(kind: &str) -> &'static str {
    // 仅用于无文本事件；有文本走 InputEvent::to_json
    match kind {
        "ime_enabled" => r#"{"kind":"ime_enabled","node_id":"","event":"","text":"","x":0,"y":0}"#,
        _ => r#"{"kind":"backspace","node_id":"","event":"","text":"","x":0,"y":0}"#,
    }
}

fn fire(cb: &Arc<Mutex<EventCallback>>, ctx: &Arc<Mutex<*mut c_void>>, json: &str) {
    if let Some(f) = *cb.lock().unwrap() {
        let c = *ctx.lock().unwrap();
        if let Ok(s) = CString::new(json) {
            f(s.as_ptr(), c);
        }
    }
}

// ---- 原生拖拽 dataTransfer 载荷槽 ----
// dragstart 回投 Go 后，业务 handler 经 C ABI 把序列化载荷写入此槽；随后的
// dragover / drop 事件从槽读出并填入 wire 的 data_transfer 字段，形成浏览器式
// 的「源 setData → 目标 getData」双向会话。桌面应用为单窗口，进程级槽足够；
// Mutex 保证 Go 回调线程与事件循环线程之间的可见性。
static DRAG_PAYLOAD: Mutex<String> = Mutex::new(String::new());

/// Go 侧在 onDragStart handler 中调用，写入本次拖拽会话的 dataTransfer 载荷。
/// 传 NULL / 空串表示清空。
#[no_mangle]
pub extern "C" fn gx_drag_set_payload(payload: *const c_char) {ffi_guard!({
    let s = unsafe { cstr(payload) };
    *DRAG_PAYLOAD.lock().unwrap() = s;
})}

/// 读取当前拖拽载荷（诊断/测试/离屏录制往返验证用）。
/// 返回值是 malloc 分配的 C 串，调用方必须用 gx_drag_payload_free 释放。
#[no_mangle]
pub extern "C" fn gx_drag_get_payload() -> *mut c_char {
    let s = DRAG_PAYLOAD.lock().unwrap().clone();
    match CString::new(s) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn gx_drag_payload_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe { drop(CString::from_raw(ptr)); }
    }
}

/// 读取当前拖拽载荷（事件循环内部使用）。
fn drag_payload() -> String {
    DRAG_PAYLOAD.lock().unwrap().clone()
}

/// 把状态机产出的 drag 信号回投为协议 wire 事件。
/// - Start / End：不带载荷（源还没有 / 会话已结束），node=拖拽源。
/// - Over / Drop：携带当前 dataTransfer 载荷，node=当前命中目标。
/// 手势状态机的统一时间基准（单调毫秒）。down / tick 必须同源，
/// 否则长按计时会错乱。进程启动后单调递增，跨 sleep 稳定。
fn gesture_now_ms() -> u128 {
    static ORIGIN: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let origin = ORIGIN.get_or_init(std::time::Instant::now);
    origin.elapsed().as_millis()
}

/// 把手势状态机产出的长按/轻扫信号回投为 wire 事件。
/// 复用 click 事件通道：kind=click、event=onLongPress/onSwipe、value=方向描述，
/// Go 接入层按 event 名派发到节点对应 handler（与 native_input_driver 的
/// longpress 事件映射同口径）。
fn fire_gesture_signals(
    cb: &Arc<Mutex<EventCallback>>,
    ctx: &Arc<Mutex<*mut c_void>>,
    signals: Vec<gesture::GestureSignal>,
    x: f32,
    y: f32,
) {
    for sig in signals {
        match sig {
            gesture::GestureSignal::LongPress { node } => {
                let ev = protocol::InputEvent {
                    kind: "click".into(),
                    node_id: node,
                    event: "onLongPress".into(),
                    x, y,
                    ..Default::default()
                };
                fire(cb, ctx, &ev.to_json());
            }
            gesture::GestureSignal::Swipe { node, dir, dx, dy } => {
                let dir_str = match dir {
                    gesture::SwipeDir::Left => "left",
                    gesture::SwipeDir::Right => "right",
                    gesture::SwipeDir::Up => "up",
                    gesture::SwipeDir::Down => "down",
                };
                let ev = protocol::InputEvent {
                    kind: "click".into(),
                    node_id: node,
                    event: "onSwipe".into(),
                    value: format!("{dir_str}:{dx:.1},{dy:.1}"),
                    x, y,
                    ..Default::default()
                };
                fire(cb, ctx, &ev.to_json());
            }
        }
    }
}

fn fire_drag_signals(
    cb: &Arc<Mutex<EventCallback>>,
    ctx: &Arc<Mutex<*mut c_void>>,
    signals: Vec<drag::DragSignal>,
    x: f32,
    y: f32,
) {
    for sig in signals {
        match sig {
            drag::DragSignal::Start { node } => {
                fire(cb, ctx, &protocol::InputEvent::drag(&node, "onDragStart", x, y, "").to_json());
            }
            drag::DragSignal::End { node } => {
                fire(cb, ctx, &protocol::InputEvent::drag(&node, "onDragEnd", x, y, "").to_json());
            }
            drag::DragSignal::Over { node } => {
                fire(cb, ctx, &protocol::InputEvent::drag(&node, "onDragOver", x, y, &drag_payload()).to_json());
            }
            drag::DragSignal::Drop { node } => {
                fire(cb, ctx, &protocol::InputEvent::drag(&node, "onDrop", x, y, &drag_payload()).to_json());
                // drop 已投递：会话结束，清空载荷槽供下一次拖拽。
                *DRAG_PAYLOAD.lock().unwrap() = String::new();
            }
        }
    }
}

/// 请求关闭：设置 shutdown 并通过 proxy 唤醒事件循环退出。
/// 注意：这里【不释放】Backend 内存——pump 可能仍在使用它（评审 P0 生命周期竞争）。
/// 宿主观测到 gx_window_pump 返回 0 后调用 gx_window_destroy 释放。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_close(handle: *mut c_void) {ffi_guard!({
    if handle.is_null() {
        return;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    {
        let mut q = backend.queue.lock().unwrap();
        q.shutdown = true;
        q.wake(GxEvent::Close);
    }
})}

/// 真正释放 Backend（Arc::from_raw 归还调用方持有的那份强引用）。
/// Go 侧必须在 gx_window_pump 返回 0（事件循环已退出）之后调用。
/// 释放前兜底清空渲染器槽 / winit 应用状态 / 事件循环，保证 GPU 资源先于
/// Backend 析构（pump Exit 路径已清，这里覆盖「未泵即 destroy」的短生命周期）。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_destroy(handle: *mut c_void) {ffi_guard!({
    if !handle.is_null() {
        unsafe {
            let backend = Arc::from_raw(handle as *const Backend);
            backend.hub.shutdown(); // 渲染线程有序退出（幂等；未泵即 destroy 也覆盖）
            if let Ok(mut slot) = backend.app.lock() {
                *slot = None; // 先 drop WinitApp（持窗口 Arc）
            }
            if let Ok(mut slot) = backend.el.lock() {
                *slot = None; // 再 drop 事件循环（surface 随之失效）
            }
            if let Ok(mut slot) = backend.renderer.lock() {
                *slot = None;
            }
            drop(backend);
        }
    }
})}

/// VSync 模式码 ↔ wgpu PresentMode（P4.5 VSyncControl）：
/// 0=Fifo（默认，帧节奏对齐屏幕刷新率——真高刷路径）
/// 1=Mailbox（三缓冲替换，低延迟不撕裂；X11 多数驱动不支持）
/// 2=Immediate（关 vsync 立即上屏，可能撕裂——240fps 压测/极限低延迟专用）。
fn vsync_mode(code: u8) -> wgpu::PresentMode {
    match code {
        1 => wgpu::PresentMode::Mailbox,
        2 => wgpu::PresentMode::Immediate,
        _ => wgpu::PresentMode::Fifo,
    }
}

/// 运行时切换 vsync/present 模式。渲染器已创建则立即 reconfigure 生效；
/// 未创建（首窗前）仅记录请求，由 resumed 应用。
/// 返回 0=成功；1=surface 不支持该模式（保持原值，请求仍记录）；2=参数/句柄无效。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_set_vsync(handle: *mut c_void, mode: c_int) -> c_int {ffi_guard!(-1, {
    if handle.is_null() || !(0..=2).contains(&mode) {
        return 2;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    backend
        .vsync
        .store(mode as u8, std::sync::atomic::Ordering::Relaxed);
    let m = vsync_mode(mode as u8);
    // P4.6：surface/present 模式归渲染线程。已创建则校验支持集合并通知重配置；
    // 未创建（首窗前）仅记录请求，resumed 启动渲染线程时应用。
    let supported = {
        let modes = backend.hub.present_modes.lock().unwrap();
        modes.is_empty() || modes.contains(&m) // 空 = 未初始化（首窗前）
    };
    if !supported {
        return 1;
    }
    backend.hub.apply_present_mode(m);
    0
})}

/// 读取当前请求的 vsync 模式码（0/1/2；句柄无效返回 -1）。诊断用。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_get_vsync(handle: *mut c_void) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return -1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    backend.vsync.load(std::sync::atomic::Ordering::Relaxed) as c_int
})}

/// 鼠标穿透开关（MousePassthrough，整窗级）。enabled!=0 = 整窗穿透（点击落到
/// 下层窗口）；0 = 恢复正常接收。
///
/// 返回 0=成功；1=空句柄；2=平台不支持/系统库缺失（错误经 eprintln 记录）。
/// 窗口未创建（首 pump 前）：只缓存请求，resumed 创建窗口后自动应用——这与
/// gx_window_set_vsync 的创建期语义一致，Go 侧可在 openEntry 装配段直接调用。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_set_mouse_passthrough(handle: *mut c_void, mode: c_int) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return 1;
    }
    if !(0..=2).contains(&mode) {
        return 2;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    backend
        .passthrough
        .store(mode as u8, std::sync::atomic::Ordering::Relaxed);
    // 已有窗口：立即应用；没有：等 resumed 应用。
    let win = backend.window.lock().unwrap().clone();
    let Some(w) = win else {
        return 0;
    };
    match mode {
        // 整窗级：立即切换。
        1 => match crate::passthrough::set_mouse_passthrough(&w, true) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[rust-backend] mouse passthrough: {e}");
                3
            }
        },
        // 关闭：恢复正常接收（全窗口输入形状）。
        0 => match crate::passthrough::set_mouse_passthrough(&w, false) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[rust-backend] mouse passthrough: {e}");
                3
            }
        },
        // 区域级：输入形状随帧更新——清缓存并立即用当前 DisplayList 应用一次
        // （渲染器未就绪时由首帧 RedrawRequested 应用）。
        _ => {
            let mut slot = backend.renderer.lock().unwrap();
            if let Some(r) = slot.as_mut() {
                r.invalidate_region();
                let scale = w.scale_factor() as f32;
                if let Some(rects) = r.take_region_rects(scale) {
                    if let Err(e) = crate::passthrough::apply_input_shape(&w, &rects) {
                        eprintln!("[rust-backend] mouse passthrough(region): {e}");
                        return 3;
                    }
                }
            }
            0
        }
    }
})}

/// P1-3：按焦点开关 IME。Go 侧仅在文本输入节点获焦时传 on=1，失焦传 0。
/// 窗口未创建时先缓存状态，resumed 建窗后应用。返回 0=ok，1=handle 空。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_set_ime_allowed(handle: *mut c_void, on: c_int) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return 1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let allowed = if on != 0 { 1 } else { 0 };
    backend
        .ime_allowed
        .store(allowed, std::sync::atomic::Ordering::Relaxed);
    let win = backend.window.lock().unwrap().clone();
    if let Some(w) = win {
        w.set_ime_allowed(allowed != 0);
        if allowed != 0 {
            let (x, y, ww, hh) = *backend.ime_cursor.lock().unwrap();
            if ww > 0.0 && hh > 0.0 {
                w.set_ime_cursor_area(
                    winit::dpi::PhysicalPosition::new(x as f64, y as f64),
                    winit::dpi::PhysicalSize::new(ww as f64, hh as f64),
                );
            }
        }
    }
    0
})}

/// P1-3：下发 IME 候选框锚点（caret 物理像素矩形 x,y,w,h）。
/// Go 侧在输入框 focus / caret 移动时调用，winit 据此定位系统输入法候选窗，
/// 修复「候选窗固定飘在窗口左上角」问题。返回 0=ok，1=handle 空。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_window_set_ime_cursor_area(
    handle: *mut c_void,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return 1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    *backend.ime_cursor.lock().unwrap() = (x, y, w, h);
    let allowed = backend.ime_allowed.load(std::sync::atomic::Ordering::Relaxed) != 0;
    let win = backend.window.lock().unwrap().clone();
    if let (true, Some(win)) = (allowed, win) {
        if w > 0.0 && h > 0.0 {
            win.set_ime_cursor_area(
                winit::dpi::PhysicalPosition::new(x as f64, y as f64),
                winit::dpi::PhysicalSize::new(w as f64, h as f64),
            );
        }
    }
    0
})}

/// E2E 调试导出：{"win_w":..,"win_h":..,"boxes":[{label,testid,kind,x,y,w,h},...]}。
/// 返回堆上 C 字符串，调用方用 gx_window_debug_free 释放；空场景返回 "boxes":[]。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_debug_info(handle: *mut c_void) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if handle.is_null() {
        return CString::default().into_raw();
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let json = match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_ref() {
            Some(r) => r.debug_boxes_json(),
            None => r#"{"win_w":0,"win_h":0,"boxes":[]}"#.into(),
        },
        Err(_) => r#"{"win_w":0,"win_h":0,"boxes":[]}"#.into(),
    };
    match CString::new(json) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

/// 释放 gx_window_debug_info / gx_window_perf_info 返回的堆串。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub unsafe extern "C" fn gx_window_debug_free(ptr: *mut c_char) {ffi_guard!({
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
})}

/// 读取 video 节点的实时播放状态 JSON，供 ref VideoHandle 读 currentTime/
/// duration/paused 等。无该解码器返回空串。用 gx_window_debug_free 释放。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_video_state(node_id: *const c_char) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if node_id.is_null() {
        return CString::default().into_raw();
    }
    let id = unsafe { CStr::from_ptr(node_id) }.to_string_lossy();
    let json = video::state_json(&id).unwrap_or_default();
    match CString::new(json) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

/// audio 节点实时播放状态 JSON（供 ref AudioHandle）。空串表示无播放器。
#[no_mangle]
pub extern "C" fn gx_audio_state(node_id: *const c_char) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if node_id.is_null() {
        return CString::default().into_raw();
    }
    let id = unsafe { CStr::from_ptr(node_id) }.to_string_lossy();
    let json = audio::state_json(&id).unwrap_or_default();
    match CString::new(json) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

/// Inspector 性能采样导出：最近帧的 CPU 耗时 / 图元数 / FPS 汇总（JSON）。
/// 仅 GX_INSPECT=1 时采集；未启用返回 enabled:false。用 gx_window_debug_free 释放。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_perf_info(handle: *mut c_void, limit: u32) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if handle.is_null() {
        return CString::default().into_raw();
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let json = match backend.renderer.lock() {
        Ok(slot) => match slot.as_ref() {
            Some(r) => r.perf_json(limit as usize),
            None => r#"{"enabled":false,"summary":{"samples":0,"fps":0,"cpu_avg_ms":0,"cpu_max_ms":0,"prims_avg":0},"frames":[]}"#.into(),
        },
        Err(_) => r#"{"enabled":false,"summary":{"samples":0,"fps":0,"cpu_avg_ms":0,"cpu_max_ms":0,"prims_avg":0},"frames":[]}"#.into(),
    };
    match CString::new(json) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

/// Inspector 内存采样导出：最近样本的 RSS / 节点数（JSON）。
/// 仅 GX_INSPECT=1 时采集；未启用返回 enabled:false。用 gx_window_debug_free 释放。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_mem_info(handle: *mut c_void, limit: u32) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if handle.is_null() {
        return CString::default().into_raw();
    }
    let backend = unsafe { &*(handle as *const Backend) };
    let json = match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(r) => {
                // 查询驱动补采：静止窗口 prepare 不跑，靠前端轮询触发采样。
                // 每帧/每次查询都过 due() 节流，实际最多 500ms 一次。
                r.sample_mem();
                r.mem_json(limit as usize)
            }
            None => r#"{"enabled":false,"summary":{"samples":0},"samples":[]}"#.into(),
        },
        Err(_) => r#"{"enabled":false,"summary":{"samples":0},"samples":[]}"#.into(),
    };
    match CString::new(json) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

// ---- Inspector 蒙层 C ABI（gxinspect 联动调试）----
//
// 仅当应用显式启用 inspector 调试服务时才由 Go 侧调用；普通打包路径零调用、
// 零开销。set 传节点 id（十进制 nid 字符串或旧字符串 id）；clear 撤销蒙层。
// 两者都在设置成功后 request_redraw，使蒙层在下一帧可见/消失。

/// 设置要高亮的节点。返回 0=成功，1=参数无效，2=renderer 未就绪或节点未找到。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_inspector_set(handle: *mut c_void, node_id: *const c_char) -> c_int {ffi_guard!(-1, {
    if handle.is_null() || node_id.is_null() {
        return 1;
    }
    let id = unsafe { std::ffi::CStr::from_ptr(node_id) }.to_string_lossy().into_owned();
    let backend = unsafe { &*(handle as *const Backend) };
    let ok = match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(r) => {
                let hit = r.set_inspector(&id);
                if hit { r.request_redraw(); }
                hit
            }
            None => false,
        },
        Err(_) => false,
    };
    if ok { 0 } else { 2 }
})}

/// 清除 inspector 蒙层。返回 0=成功（含本就无蒙层），2=renderer 未就绪。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_inspector_clear(handle: *mut c_void) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return 1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(r) => {
                if r.clear_inspector() {
                    r.request_redraw();
                }
                0
            }
            None => 2,
        },
        Err(_) => 2,
    }
})}

/// 设置 Inspector 重绘闪烁开关（仅 GX_INSPECT=1 时有效）。
/// 开启后重建帧里 diff 变化节点并闪绿淡出；关闭立即清空闪烁。
/// 返回 0=成功（含未启用 inspector 的空操作），1=handle 无效。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_repaint_flash(handle: *mut c_void, on: c_int) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return 1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(r) => {
                r.set_repaint_flash(on != 0);
                r.request_redraw();
                0
            }
            None => 0,
        },
        Err(_) => 0,
    }
})}

// ---- Inspector 实时属性编辑 C ABI（gxinspect 联动调试）----
//
// 仅当应用显式启用 inspector 调试服务时才由 Go 侧调用；普通打包路径零调用。
// 属性覆盖表存于 Renderer，每帧在动画之后打到临时树，不受 Go 侧 apply_frame 影响。

/// 读节点生效属性（原始 props 合并编辑覆盖），JSON 对象；用 gx_window_debug_free 释放。
/// 节点未找到返回 "{}"。handle 无效返回空串。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_node_props(handle: *mut c_void, node_id: *const c_char) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if handle.is_null() || node_id.is_null() {
        return CString::default().into_raw();
    }
    let id = unsafe { std::ffi::CStr::from_ptr(node_id) }.to_string_lossy().into_owned();
    let backend = unsafe { &*(handle as *const Backend) };
    let json = match backend.renderer.lock() {
        Ok(slot) => match slot.as_ref() {
            Some(r) => r.node_props_json(&id),
            None => "{}".into(),
        },
        Err(_) => "{}".into(),
    };
    match CString::new(json) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

/// 设置节点属性覆盖。返回 0=成功，1=参数无效，2=renderer 未就绪或节点未找到。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_set_prop(
    handle: *mut c_void,
    node_id: *const c_char,
    key: *const c_char,
    value: *const c_char,
) -> c_int {ffi_guard!(-1, {
    if handle.is_null() || node_id.is_null() || key.is_null() || value.is_null() {
        return 1;
    }
    let id = unsafe { std::ffi::CStr::from_ptr(node_id) }.to_string_lossy().into_owned();
    let k = unsafe { std::ffi::CStr::from_ptr(key) }.to_string_lossy().into_owned();
    let v = unsafe { std::ffi::CStr::from_ptr(value) }.to_string_lossy().into_owned();
    let backend = unsafe { &*(handle as *const Backend) };
    let ok = match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(r) => {
                let hit = r.set_node_prop(&id, &k, &v);
                if hit { r.request_redraw(); }
                hit
            }
            None => false,
        },
        Err(_) => false,
    };
    if ok { 0 } else { 2 }
})}

/// 清除节点的一个属性覆盖（恢复原值）。返回 0=成功（含本就无覆盖），2=renderer 未就绪。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_clear_prop(
    handle: *mut c_void,
    node_id: *const c_char,
    key: *const c_char,
) -> c_int {ffi_guard!(-1, {
    if handle.is_null() || node_id.is_null() || key.is_null() {
        return 1;
    }
    let id = unsafe { std::ffi::CStr::from_ptr(node_id) }.to_string_lossy().into_owned();
    let k = unsafe { std::ffi::CStr::from_ptr(key) }.to_string_lossy().into_owned();
    let backend = unsafe { &*(handle as *const Backend) };
    match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(r) => {
                if r.clear_node_prop(&id, &k) {
                    r.request_redraw();
                }
                0
            }
            None => 2,
        },
        Err(_) => 2,
    }
})}

/// 清空全部属性覆盖（Inspector 断连时恢复所有编辑）。返回 0=成功。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_window_clear_all_props(handle: *mut c_void) -> c_int {ffi_guard!(-1, {
    if handle.is_null() {
        return 1;
    }
    let backend = unsafe { &*(handle as *const Backend) };
    match backend.renderer.lock() {
        Ok(mut slot) => match slot.as_mut() {
            Some(r) => {
                r.clear_all_prop_overrides();
                r.request_redraw();
            }
            None => {},
        },
        Err(_) => {},
    }
    0
})}

// ---- 剪贴板 C ABI（阶段 4 输入面：翻译层 Ctrl+C/V/X 消费）----
//
// arboard 进程级实例惰性创建（首次读写才建，开销可忽略）；feature 关闭时
// （wasm 构建用 --no-default-features）get 返回空串 / set no-op。

/// 进程级剪贴板实例。初始化失败（无显示服务 / Wayland 无 data-control）存 None，
/// 读写按"失败"处理而非 panic——剪贴板不可用不应拖垮渲染进程。
#[cfg(feature = "clipboard")]
#[cfg(not(target_os = "android"))]
fn clipboard() -> Option<&'static Mutex<arboard::Clipboard>> {
    static CLIP: std::sync::OnceLock<Option<Mutex<arboard::Clipboard>>> =
        std::sync::OnceLock::new();
    CLIP.get_or_init(|| arboard::Clipboard::new().ok().map(Mutex::new))
        .as_ref()
}

/// 键盘快捷键内部读取剪贴板文本（Ctrl+V）：返回 String，失败/空为 ""。
/// 与 gx_clipboard_get 共用进程级 arboard 实例；不跨 FFI，纯 Rust 内部消费。
#[cfg(not(target_os = "android"))]
fn read_clipboard_text() -> String {
    #[cfg(feature = "clipboard")]
    {
        clipboard()
            .and_then(|c| c.lock().ok())
            .and_then(|mut c| c.get_text().ok())
            .unwrap_or_default()
    }
    #[cfg(not(feature = "clipboard"))]
    {
        String::new()
    }
}

/// 读取剪贴板文本。返回堆上 C 字符串（NUL 结尾，UTF-8；失败/空返回 ""），
/// 调用方必须用 gx_clipboard_free 释放（非借用，避免栈帧生命周期纠缠）。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_clipboard_get() -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    let text: String = {
        #[cfg(feature = "clipboard")]
        {
            clipboard()
                .and_then(|c| c.lock().ok())
                .and_then(|mut c| c.get_text().ok())
                .unwrap_or_default()
        }
        #[cfg(not(feature = "clipboard"))]
        String::new()
    };
    match CString::new(text) {
        Ok(c) => c.into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

/// 释放 gx_clipboard_get 返回的堆串。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub unsafe extern "C" fn gx_clipboard_free(ptr: *mut c_char) {ffi_guard!({
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
})}

/// 写剪贴板文本（UTF-8，NUL 结尾）。返回 0 成功 / -1 失败（feature 关闭恒 -1）。
#[cfg(not(target_os = "android"))]
#[no_mangle]
pub extern "C" fn gx_clipboard_set(text: *const c_char) -> i32 {ffi_guard!(-1, {
    if text.is_null() {
        return -1;
    }
    let s = unsafe { CStr::from_ptr(text) };
    let text: &str = match s.to_str() {
        Ok(t) => t,
        Err(_) => return -1,
    };
    #[cfg(feature = "clipboard")]
    {
        match clipboard()
            .and_then(|c| c.lock().ok())
            .map(|mut c| c.set_text(text.to_string()))
        {
            Some(Ok(())) => 0,
            _ => -1,
        }
    }
    #[cfg(not(feature = "clipboard"))]
    {
        let _ = text;
        -1
    }
})}

#[no_mangle]
pub extern "C" fn gx_window_version() -> *const c_char {ffi_guard!(std::ptr::null(), {
    b"gxbackend-rust 0.3.0 (GRX3 binary protocol)\0".as_ptr() as *const c_char
})}

/// 编辑器字符 advance 实测（Go 侧 MeasureEditorAdvances 的底层）。
/// family 是 CSS font-family 栈文本（如 "Consolas, monospace"），size 是字号 px。
/// 结果写入 narrow/wide 两个出参：ASCII 样本与 CJK 样本的平均字符 advance。
/// 返回 0=成功；出参为空返回 1。与 skia 后端 MeasureEditorAdvances 语义对齐，
/// 供桌面装配层启动时注入 ui.SetCharWidth/SetWideWidth（点击换算与光标渲染依赖）。
#[no_mangle]
pub extern "C" fn gx_measure_text_advances(
    family: *const c_char,
    size: c_int,
    narrow: *mut f32,
    wide: *mut f32,
) -> c_int {ffi_guard!(-1, {
    if narrow.is_null() || wide.is_null() {
        return 1;
    }
    let stack = unsafe { cstr(family) };
    let (n, w) = crate::util::measure_advances(&stack, size.max(1) as f32);
    unsafe {
        *narrow = n;
        *wide = w;
    }
    0
})}

/// 纯 CPU 管线基准：buf 是 GRX1 帧，重复 iters 次「解析→建树→Taffy 布局→指令生成」。
/// 返回累计纳秒；解析失败返回 0。不含任何 GPU/窗口工作，供 cross-backend benchmark 调用。
#[no_mangle]
pub extern "C" fn gx_bench_frame(
    buf: *const c_uchar,
    len: c_int,
    width: f32,
    height: f32,
    iters: c_int,
) -> u64 {ffi_guard!(0, {
    if buf.is_null() || len <= 0 || iters <= 0 {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    render::bench_frame(slice, width, height, iters as u32).unwrap_or(0)
})}

/// 【通信效率实验 / bench-only】隔离 Go↔Rust 帧传输中各段成本，用于评估
/// "共享内存（消除整帧 to_vec 拷贝）"是否值得做。生产 draw 路径不调用本函数。
///
/// buf 是 GRX1/GRX3 全量帧；iters 在 Rust 内循环以摊销 cgo 开销。
/// mode：
///   0 = 当前 draw 语义：每轮 slice.to_vec()（整帧 memcpy）+ parse + from_frame
///   1 = 共享内存语义：直接借 Go buffer 视图 parse + from_frame，零拷贝
///   2 = 纯 memcpy 基线：每轮只 slice.to_vec() 并 black_box，隔离拷贝成本
///   3 = 纯 parse 基线：每轮只 FrameView::parse，隔离解析成本
/// 返回累计纳秒；解析失败或参数非法返回 0。
#[no_mangle]
pub extern "C" fn gx_bench_comm(
    buf: *const c_uchar,
    len: c_int,
    iters: c_int,
    mode: c_int,
) -> u64 {ffi_guard!(0, {
    if buf.is_null() || len <= 0 || iters <= 0 {
        return 0;
    }
    use crate::binprotocol::FrameView;
    use crate::scene::SceneNode;
    let slice = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let start = std::time::Instant::now();
    let mut sink = 0usize;
    match mode {
        0 => {
            for _ in 0..iters {
                let owned = slice.to_vec(); // 与 gx_window_draw 相同的整帧拷贝
                if let Some(v) = FrameView::parse(&owned) {
                    if let Some(t) = SceneNode::from_frame(&v) {
                        sink = sink.wrapping_add(t.count_nodes() as usize);
                    }
                }
                std::hint::black_box(&owned);
            }
        }
        1 => {
            for _ in 0..iters {
                // 共享内存：Rust 直接借视图，无 to_vec
                if let Some(v) = FrameView::parse(slice) {
                    if let Some(t) = SceneNode::from_frame(&v) {
                        sink = sink.wrapping_add(t.count_nodes() as usize);
                    }
                }
            }
        }
        2 => {
            for _ in 0..iters {
                let owned = slice.to_vec();
                sink = sink.wrapping_add(owned.len());
                std::hint::black_box(&owned);
            }
        }
        _ => {
            for _ in 0..iters {
                if let Some(v) = FrameView::parse(slice) {
                    sink = sink.wrapping_add(v.node_count);
                }
            }
        }
    }
    let ns = start.elapsed().as_nanos() as u64;
    std::hint::black_box(sink);
    ns
})}

/// 缓存命中路径基准：同一棵树重复提交（签名不变 → 布局复用，只跑 emit）。
/// 与 gx_bench_frame 的比值 = 纯绘制属性变化帧相对全量帧的加速比
/// （BACKEND_ARCHITECTURE_V2 阶段 3 布局缓存验收）。
#[no_mangle]
pub extern "C" fn gx_bench_frame_cached(
    buf: *const c_uchar,
    len: c_int,
    width: f32,
    height: f32,
    iters: c_int,
) -> u64 {ffi_guard!(0, {
    if buf.is_null() || len <= 0 || iters <= 0 {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    render::bench_frame_cached(slice, width, height, iters as u32).unwrap_or(0)
})}

// ---- 镜像一致性探针（纯 CPU，不依赖窗口/GPU）----
//
// 供 Go 侧集成测试验证「Go Scene → 二进制帧 → Rust 镜像」端到端一致性：
// 复用与 Renderer::apply_frame 完全相同的 GRX1/GRX2 消费逻辑，喂一串帧后
// 可查询镜像节点数与规范化摘要，从而对 1000 节点增删/条件切换做断言。

struct MirrorSession {
    scene: Option<crate::scene::SceneNode>,
    applied: u64,
    failed: u64,
}

static MIRROR: std::sync::OnceLock<Mutex<MirrorSession>> = std::sync::OnceLock::new();

fn mirror() -> &'static Mutex<MirrorSession> {
    MIRROR.get_or_init(|| {
        Mutex::new(MirrorSession {
            scene: None,
            applied: 0,
            failed: 0,
        })
    })
}

/// 重置镜像会话（清空基线树与计数）。
#[no_mangle]
pub extern "C" fn gx_mirror_reset() {ffi_guard!({
    let mut m = mirror().lock().unwrap();
    m.scene = None;
    m.applied = 0;
    m.failed = 0;
})}

/// 喂一帧到镜像：GRX1 全量重建，GRX2 增量打补丁（与 Renderer::apply_frame 同源）。
/// 返回 0=成功应用，1=无基线时收到增量，2=无法解析。
#[no_mangle]
pub extern "C" fn gx_mirror_apply(buf: *const c_uchar, len: c_int) -> c_int {ffi_guard!(-1, {
    if buf.is_null() || len <= 0 {
        return 2;
    }
    let slice = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let mut m = mirror().lock().unwrap();
    if let Some(view) = crate::binprotocol::FrameView::parse(slice) {
        if let Some(root) = crate::scene::SceneNode::from_frame(&view) {
            m.scene = Some(root);
            m.applied += 1;
            return 0;
        }
        m.failed += 1;
        return 2;
    }
    if let Some(delta) = crate::scene::DeltaView::parse(slice) {
        if let Some(root) = m.scene.as_mut() {
            delta.apply(root);
            m.applied += 1;
            return 0;
        }
        // 无基线收到增量：与真实 Renderer 一致，拒绝（应由 FullSync 全量恢复）。
        m.failed += 1;
        return 1;
    }
    m.failed += 1;
    2
})}

/// 返回镜像节点总数（含 root）。无镜像返回 0。
#[no_mangle]
pub extern "C" fn gx_mirror_node_count() -> c_int {ffi_guard!(-1, {
    fn count(n: &crate::scene::SceneNode) -> i32 {
        1 + n.children.iter().map(count).sum::<i32>()
    }
    let m = mirror().lock().unwrap();
    m.scene.as_ref().map(count).unwrap_or(0)
})}

/// 把镜像扁平化为 "id:text\n..." 写入调用方缓冲，返回写入字节数（不含结尾 0）。
/// 缓冲不足时返回 -1。供 Go 侧做内容级一致性断言。
#[no_mangle]
pub extern "C" fn gx_mirror_dump(out: *mut c_char, cap: c_int) -> c_int {ffi_guard!(-1, {
    if out.is_null() || cap <= 0 {
        return -1;
    }
    let m = mirror().lock().unwrap();
    let mut s = String::new();
    fn walk(n: &crate::scene::SceneNode, s: &mut String) {
        // 身份摘要：id 字符串优先（GRX1/测试），GRX3 回退 nid 十进制。
        if !n.id.is_empty() {
            s.push_str(&n.id);
        } else if n.nid != 0 {
            s.push_str(&n.nid.to_string());
        }
        s.push(':');
        s.push_str(&n.text);
        s.push('\n');
        for c in &n.children {
            walk(c, s);
        }
    }
    if let Some(root) = m.scene.as_ref() {
        walk(root, &mut s);
    }
    let bytes = s.as_bytes();
    if bytes.len() + 1 > cap as usize {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    bytes.len() as c_int
})}

/// 返回成功/失败应用次数（编码为 applied<<32 | failed），供测试断言恢复路径。
#[no_mangle]
pub extern "C" fn gx_mirror_counts() -> u64 {ffi_guard!(0, {
    let m = mirror().lock().unwrap();
    ((m.applied as u64) << 32) | (m.failed & 0xFFFF_FFFF)
})}

// ---------- GPU Offscreen：真实场景树 → 真实 GPU 离屏渲染 → 像素回读 ----------
//
// 这是"Offscreen 作为正式运行能力"的 GPU 模式入口：复用 Renderer 的完整
// 布局/文本整形/GpuFrame 构建链路（prepare 不碰 surface），再用 gx_gpu::Offscreen
// 走真实 wgpu+WGSL 管线渲染到离屏 texture 并 readback。CPU 通过不代表 GPU 正确，
// 故本入口与 Skia CPU 离屏分别测试，不得相互替代。

/// 用真实 GPU 离屏渲染一帧场景树，回读 RGBA8888 像素到 out。
/// 参数：buf/len = GRX 二进制场景帧（与 gx_window_draw 同源序列化）；
///   w/h = 物理像素尺寸；dpr = 设备像素比；out/cap = 调用方像素缓冲。
/// 返回：0=成功；1=参数非法；2=无 GPU adapter（明确上报，不回退 CPU）；
///   3=场景帧解析/构建失败；-1=缓冲不足；-2=回读失败。
#[no_mangle]
pub extern "C" fn gx_offscreen_render_scene(
    buf: *const c_uchar, len: c_int,
    w: c_int, h: c_int, dpr: f32,
    out: *mut c_uchar, cap: c_int,
) -> c_int {ffi_guard!(-1, {
    if buf.is_null() || out.is_null() || len <= 0 || w <= 0 || h <= 0 {
        return 1;
    }
    let (w, h) = (w as u32, h as u32);
    let frame_bytes = unsafe { std::slice::from_raw_parts(buf, len as usize) };

    // 0) adapter 预检：Renderer::new 内部 request_adapter().expect 会在无 GPU 时
    //    panic，故先在此明确探测，无 adapter 返回 2（绝不回退 CPU）。
    if gx_offscreen_available() == 0 {
        eprintln!("[gx_offscreen] no GPU adapter for offscreen render (no CPU fallback)");
        return 2;
    }

    // 1) 构造无窗口离屏 Renderer（surface 创建失败已降级为 None，prepare 不碰它）。
    let provider = std::sync::Arc::new(crate::render::OffscreenProvider::new(w, h, dpr));
    let mut renderer = pollster::block_on(crate::render::Renderer::new(provider));

    // 2) 灌入真实场景帧 → prepare 构建 GpuFrame + 填充 glyphon atlas。
    if !renderer.apply_frame(frame_bytes) {
        return 3;
    }
    let Some((frame, text)) = renderer.prepare() else { return 3 };

    // 3) 复用 Renderer 自身 GPU 上下文离屏渲染：形状 + 文本同一 pass，回读 RGBA8888。
    //    绝不能另建独立 gx_gpu::Offscreen——跨 device 的 atlas 文本会丢失。
    let Ok(rgba) = renderer.render_offscreen_rgba(&frame, &text) else {
        return -2;
    };
    if (cap as usize) < rgba.len() {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(rgba.as_ptr(), out, rgba.len()) };
    0
})}

/// CPUI CPU 离屏渲染（形态 A 桥接，与 DEEIX-AI/cpui 表现一致）：
/// 与 `gx_offscreen_render_scene` 完全同源的 场景帧→Renderer→GpuFrame 链路，
/// 末端不用 wgpu，而交给 `gox_render_cpu::CpuRenderer`（cpui-render 原生 API）做
/// 形状 + 文本光栅化。用于：
///   1) 无 GPU 环境下仍能离屏出图（CPU 后端）；
///   2) 与 GPU 版同场景截图对照，验证 CPUI 桥接表现一致。
/// 几何链路同源保证两个后端拿到的 `GpuFrame` 逐指令一致；差异只在光栅化实现。
/// 参数/返回码与 `gx_offscreen_render_scene` 一致（含无 adapter 返回 2，
/// 因为 prepare 仍需 Renderer 构造）。输出 RGBA8888 w×h×4。
/// 仅在 feature "cpui" 下编译（依赖独立仓 gox-render-cpu）。
#[cfg(feature = "cpui")]
#[no_mangle]
pub extern "C" fn gx_offscreen_render_scene_cpu(
    buf: *const c_uchar, len: c_int,
    w: c_int, h: c_int, dpr: f32,
    out: *mut c_uchar, cap: c_int,
) -> c_int {ffi_guard!(-1, {
    if buf.is_null() || out.is_null() || len <= 0 || w <= 0 || h <= 0 {
        return 1;
    }
    let (w, h) = (w as u32, h as u32);
    let frame_bytes = unsafe { std::slice::from_raw_parts(buf, len as usize) };

    if gx_offscreen_available() == 0 {
        eprintln!("[gx_offscreen] no GPU adapter for cpu-scene prepare");
        return 2;
    }
    let provider = std::sync::Arc::new(crate::render::OffscreenProvider::new(w, h, dpr));
    let mut renderer = pollster::block_on(crate::render::Renderer::new(provider));
    if !renderer.apply_frame(frame_bytes) {
        return 3;
    }
    let Some((frame, _gpu_text)) = renderer.prepare() else { return 3 };
    let cpu_texts = renderer.cpu_text_specs();

    let mut cpu = match gox_render_cpu::CpuRenderer::offscreen(w, h, 1.0, frame.clear) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[gx_offscreen] cpu renderer init failed: {e}");
            return -2;
        }
    };
    let snap = match cpu.render_with_text(&frame, &cpu_texts) {
        Some(s) => s,
        None => return -2,
    };
    if snap.width != w || snap.height != h {
        eprintln!("[gx_offscreen] cpu snapshot {}x{} != {}x{}", snap.width, snap.height, w, h);
        return -2;
    }
    // cpui-render 的像素为 0xAARRGGBB（u32）→ RGBA8888 字节，与 GPU 版输出同格式。
    if (cap as usize) < snap.pixels.len() * 4 {
        return -1;
    }
    for (i, &p) in snap.pixels.iter().enumerate() {
        let a = ((p >> 24) & 0xff) as u8;
        let r = ((p >> 16) & 0xff) as u8;
        let g = ((p >> 8) & 0xff) as u8;
        let b = (p & 0xff) as u8;
        let dst = i * 4;
        unsafe {
            *out.add(dst) = r;
            *out.add(dst + 1) = g;
            *out.add(dst + 2) = b;
            *out.add(dst + 3) = a;
        }
    }
    0
})}

/// Inspector 蒙层离屏渲染验证：与 gx_offscreen_render_scene 同源，但在 prepare
/// 前对指定节点 set_inspector，输出带蒙层的 RGBA8888。供 e2e 像素断言
/// （暗化环 / 选中区透亮 / 描边 / 角标 / 标签）使用，不依赖真实窗口/compositor。
/// node_id 为空串时等价于普通离屏渲染（无蒙层）。
#[no_mangle]
pub extern "C" fn gx_offscreen_render_inspector(
    buf: *const c_uchar, len: c_int,
    w: c_int, h: c_int, dpr: f32,
    node_id: *const c_char,
    out: *mut c_uchar, cap: c_int,
) -> c_int {ffi_guard!(-1, {
    if buf.is_null() || out.is_null() || len <= 0 || w <= 0 || h <= 0 {
        return 1;
    }
    let (w, h) = (w as u32, h as u32);
    let frame_bytes = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    if gx_offscreen_available() == 0 {
        eprintln!("[gx_offscreen] no GPU adapter for inspector offscreen render");
        return 2;
    }
    let provider = std::sync::Arc::new(crate::render::OffscreenProvider::new(w, h, dpr));
    let mut renderer = pollster::block_on(crate::render::Renderer::new(provider));
    if !renderer.apply_frame(frame_bytes) {
        return 3;
    }
    if !node_id.is_null() {
        let id = unsafe { std::ffi::CStr::from_ptr(node_id) }.to_string_lossy();
        if !id.is_empty() && !renderer.set_inspector(&id) {
            return 4; // 节点未找到
        }
    }
    let Some((frame, text)) = renderer.prepare() else { return 3 };
    let Ok(rgba) = renderer.render_offscreen_rgba(&frame, &text) else { return -2; };
    if (cap as usize) < rgba.len() {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(rgba.as_ptr(), out, rgba.len()) };
    0
})}

/// GPU 离屏导出全节点布局盒（probe 位置断言用）。
///
/// 与 gx_offscreen_render_scene 同源：new Renderer → apply_frame → prepare，
/// 从 renderer.display.node_boxes（scan 全树收集，含无事件的静态 div/span）
/// 序列化出 JSON：{"w":..,"h":..,"boxes":[{"id":nid,"x":..,"y":..,"w":..,"h":..}]}。
/// nid 即 GRX3 帧直传的 node_id（= Go 侧 gxscene.NodeID），probe 按它反查绝对坐标。
///
/// 只做 prepare（布局 + 指令构建），不跑 GPU draw——布局盒在 prepare 阶段已产出，
/// 无需重复光栅化。返回堆上 C 串，调用方用 gx_offscreen_boxes_free 释放；
/// 无 adapter / 解析失败返回空 boxes（绝不回退 CPU 数据）。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_offscreen_node_boxes(
    buf: *const c_uchar, len: c_int,
    w: c_int, h: c_int, dpr: f32,
) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if buf.is_null() || len <= 0 || w <= 0 || h <= 0 {
        return CString::default().into_raw();
    }
    if gx_offscreen_available() == 0 {
        eprintln!("[gx_offscreen] no GPU adapter for node_boxes export");
        return CString::default().into_raw();
    }
    let (wu, hu) = (w as u32, h as u32);
    let frame_bytes = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let provider = std::sync::Arc::new(crate::render::OffscreenProvider::new(wu, hu, dpr));
    let mut renderer = pollster::block_on(crate::render::Renderer::new(provider));
    if !renderer.apply_frame(frame_bytes) {
        return CString::default().into_raw();
    }
    let _ = renderer.prepare();

    #[derive(serde::Serialize)]
    struct BoxJson { id: u64, x: f32, y: f32, w: f32, h: f32 }
    #[derive(serde::Serialize)]
    struct BoxesJson { w: f32, h: f32, text_ops: usize, boxes: Vec<BoxJson> }
    let out = BoxesJson {
        w: w as f32,
        h: h as f32,
        text_ops: renderer.display_text_count(),
        boxes: renderer.display_node_boxes()
            .iter()
            .map(|&(x, y, bw, bh, nid)| BoxJson { id: nid, x, y, w: bw, h: bh })
            .collect(),
    };
    match serde_json::to_string(&out) {
        Ok(s) => CString::new(s).unwrap_or_default().into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

// Android 上 probe 离屏导出不参与主渲染链路，但 Go 侧 ffi.go 无条件引用这两个符号。
// 若在 Android 静态库中缺失，libgoandroid.so 会留下 undefined 符号导致 dlopen 失败
// （UnsatisfiedLinkError: cannot locate symbol "gx_offscreen_boxes_free"）。
// 这里提供与桌面实现配对的空存根：仅满足链接，永不返回有效数据（probe 只在桌面跑）。
#[no_mangle]
#[cfg(target_os = "android")]
pub extern "C" fn gx_offscreen_node_boxes(
    _buf: *const c_uchar, _len: c_int,
    _w: c_int, _h: c_int, _dpr: f32,
) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    CString::default().into_raw()
})}

/// 释放 gx_offscreen_node_boxes 返回的堆串。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub unsafe extern "C" fn gx_offscreen_boxes_free(ptr: *mut c_char) {ffi_guard!({
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
})}

// Android 存根：与上面的空 node_boxes 配对，正确释放其返回的空 C 串。
#[no_mangle]
#[cfg(target_os = "android")]
pub unsafe extern "C" fn gx_offscreen_boxes_free(ptr: *mut c_char) {ffi_guard!({
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
})}

/// L4 原生输入链路：用真实 Renderer 命中测试把「物理坐标」翻译成 InputEvent。
///
/// 这是 backend-integration 级输入转换的核心 C ABI：与生产窗口输入处理
/// （lib.rs WindowEvent::MouseInput → renderer.hit_click/hit_input）复用**同一**
/// 命中规则（浮层优先、最小面积、裁剪检查），只是输入源从 winit 事件改为
/// probe 主动注入的物理坐标。返回值是可直接回投 goEventBridge 的 InputEvent wire。
///
/// 参数：buf/len = GRX 二进制场景帧；w/h/dpr = 视口；
///   kind = "click" | "input"（input 用于定位输入框并回投 focus）；
///   x/y = 逻辑像素坐标；value = 控件值（input 时用，可空）。
/// 返回：命中成功 → InputEvent JSON 堆串（含 node_id/event/x/y/kind）；
///   未命中 / 无 adapter / 解析失败 → 空串。调用方用 gx_native_event_free 释放。
#[no_mangle]
#[cfg(not(target_os = "android"))]
pub extern "C" fn gx_native_hit(
    buf: *const c_uchar, len: c_int,
    w: c_int, h: c_int, dpr: f32,
    kind: *const c_char, x: f32, y: f32, value: *const c_char,
) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    if buf.is_null() || len <= 0 || w <= 0 || h <= 0 || kind.is_null() {
        return CString::default().into_raw();
    }
    if gx_offscreen_available() == 0 {
        eprintln!("[gx_native_hit] no GPU adapter for native input hit");
        return CString::default().into_raw();
    }
    let kind_s = unsafe { CStr::from_ptr(kind) }.to_string_lossy();
    let value_s = if value.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(value) }.to_string_lossy().into_owned()
    };
    let (wu, hu) = (w as u32, h as u32);
    let frame_bytes = unsafe { std::slice::from_raw_parts(buf, len as usize) };
    let provider = std::sync::Arc::new(crate::render::OffscreenProvider::new(wu, hu, dpr));
    let mut renderer = pollster::block_on(crate::render::Renderer::new(provider));
    if !renderer.apply_frame(frame_bytes) {
        return CString::default().into_raw();
    }
    let _ = renderer.prepare();

    // 与生产 MouseInput 同一命中链：click → hit_click，input → hit_input（focus）。
    let ev = match kind_s.as_ref() {
        "input" => renderer.hit_input(x, y),
        _ => renderer.hit_click(x, y),
    };
    let Some(mut ev) = ev else {
        return CString::default().into_raw();
    };
    // input 命中回投 focus 事件并带上控件值；click 保留 hit_click 的事件名。
    if kind_s == "input" {
        ev.kind = "input".into();
        ev.value = value_s;
    }
    match serde_json::to_string(&ev) {
        Ok(s) => CString::new(s).unwrap_or_default().into_raw(),
        Err(_) => CString::default().into_raw(),
    }
})}

// Android 存根：仅满足 Go 侧 ffi.go 链接，probe 原生输入只在桌面跑。
#[no_mangle]
#[cfg(target_os = "android")]
pub extern "C" fn gx_native_hit(
    _buf: *const c_uchar, _len: c_int,
    _w: c_int, _h: c_int, _dpr: f32,
    _kind: *const c_char, _x: f32, _y: f32, _value: *const c_char,
) -> *mut c_char {ffi_guard!(std::ptr::null_mut(), {
    CString::default().into_raw()
})}

/// 释放 gx_native_hit 返回的堆串。
#[no_mangle]
pub unsafe extern "C" fn gx_native_event_free(ptr: *mut c_char) {ffi_guard!({
    if !ptr.is_null() {
        drop(CString::from_raw(ptr));
    }
})}

/// 探测本构建是否具备 GPU 离屏能力（无需渲染）。返回 1=可用，0=无 adapter。
#[no_mangle]
pub extern "C" fn gx_offscreen_available() -> c_int {ffi_guard!(-1, {
    let instance = wgpu::Instance::new(gx_gpu::wgpu::gx_gpu_backend_env_override());
    match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) {
        Ok(_) => 1,
        Err(_) => 0,
    }
})}

// ---------- 防 fat-LTO 死代码消除（实测踩坑） ----------
//
// staticlib + lto="fat" 下，未被任何导出符号可达代码引用的 #[no_mangle] 入口
// 会被 LTO 连同对象一起消除（rustc 1.100 实测：gx_offscreen_* 与
// gx_gpu_new_offscreen 整组消失，cgo 链接报 undefined reference）。
// 用 #[used] 静态函数指针引用它们，强制标记为保留；#[used] 保证静态本身
// 落盘，函数经常量初始化器可达 → LTO 不消除。

#[used]
pub static GX_KEEPALIVE_OFFSCREEN_RENDER_SCENE: extern "C" fn(
    buf: *const c_uchar, len: c_int, w: c_int, h: c_int, dpr: f32,
    out: *mut c_uchar, cap: c_int,
) -> c_int = gx_offscreen_render_scene;

#[cfg(feature = "cpui")]
#[used]
pub static GX_KEEPALIVE_OFFSCREEN_RENDER_SCENE_CPU: extern "C" fn(
    buf: *const c_uchar, len: c_int, w: c_int, h: c_int, dpr: f32,
    out: *mut c_uchar, cap: c_int,
) -> c_int = gx_offscreen_render_scene_cpu;

#[used]
pub static GX_KEEPALIVE_OFFSCREEN_RENDER_INSPECTOR: extern "C" fn(
    buf: *const c_uchar, len: c_int, w: c_int, h: c_int, dpr: f32,
    node_id: *const c_char, out: *mut c_uchar, cap: c_int,
) -> c_int = gx_offscreen_render_inspector;

#[used]
pub static GX_KEEPALIVE_OFFSCREEN_NODE_BOXES: extern "C" fn(
    buf: *const c_uchar, len: c_int, w: c_int, h: c_int, dpr: f32,
) -> *mut c_char = gx_offscreen_node_boxes;

#[used]
pub static GX_KEEPALIVE_OFFSCREEN_BOXES_FREE: unsafe extern "C" fn(ptr: *mut c_char) =
    gx_offscreen_boxes_free;

#[used]
pub static GX_KEEPALIVE_OFFSCREEN_AVAILABLE: extern "C" fn() -> c_int = gx_offscreen_available;

#[used]
pub static GX_KEEPALIVE_NATIVE_HIT: extern "C" fn(
    buf: *const c_uchar, len: c_int, w: c_int, h: c_int, dpr: f32,
    kind: *const c_char, x: f32, y: f32, value: *const c_char,
) -> *mut c_char = gx_native_hit;

#[used]
pub static GX_KEEPALIVE_NATIVE_EVENT_FREE: unsafe extern "C" fn(ptr: *mut c_char) =
    gx_native_event_free;

#[used]
pub static GX_KEEPALIVE_GPU_NEW_OFFSCREEN: extern "C" fn(w: i32, h: i32) -> *mut gx_gpu::capi::GxGpuDev =
    gx_gpu::capi::gx_gpu_new_offscreen;

#[cfg(all(feature = "cpui", not(target_os = "android")))]
#[used]
pub static GX_KEEPALIVE_WINDOW_NEW_CPUI: extern "C" fn(
    w: c_int, h: c_int, title: *const c_char, decorated: c_int,
    transparent: c_int, always_on_top: c_int, opacity: f32,
) -> *mut c_void = gx_window_new_cpui;

#[cfg(test)]
mod frame_queue_tests {
    use super::*;

    #[test]
    fn queue_backpressure_drops_stale_and_requests_fullsync() {
        // 背压语义（BACKEND_ARCHITECTURE_V2 §六.2）：pending 达阈值后有界回压——
        // 丢弃全部未消费增量帧 + needs_fullsync，Go Host 下一帧全量重建镜像。
        // 高刷目标 = 及时显示最新的正确状态，不是把中间画面排队播完。
        let mut q = FrameQueue::new();
        let total = MAX_PENDING_FRAMES + 7;
        for i in 0..total {
            q.enqueue(vec![i as u8]);
        }
        assert_eq!(q.submitted, total as u64);
        // 过载触发一次背压：丢弃 120 帧积压，之后 121..127 逐帧入队 → 7 帧。
        assert_eq!(q.pending.len(), 7);
        assert_eq!(q.peak_pending, MAX_PENDING_FRAMES);
        assert_eq!(q.overload_events, 1);
        // FullSync 请求置位且读后清零。
        assert!(q.take_fullsync());
        assert!(!q.take_fullsync(), "FullSync 请求应读后清零");

        let batch = q.drain_all();
        assert_eq!(batch.len(), 7);
        assert!(q.pending.is_empty());
        assert!(q.first_enqueue.is_none());
        assert!(q.stats()[3] >= 1, "过载事件应上报");
    }

    #[test]
    fn queue_backpressure_repeats_on_sustained_overload() {
        // 持续过载（Go 侧迟迟不消费）：每次越过阈值都再次背压，不无限堆积。
        let mut q = FrameQueue::new();
        for _ in 0..(MAX_PENDING_FRAMES * 2 + 5) {
            q.enqueue(vec![0]);
        }
        assert_eq!(q.overload_events, 2);
        assert!(q.pending.len() <= MAX_PENDING_FRAMES);
        assert!(q.take_fullsync());
    }

    #[test]
    fn queue_stats_reset_latency_on_new_batch() {
        let mut q = FrameQueue::new();
        q.enqueue(vec![1, 2, 3]);
        let _ = q.drain_all();
        q.enqueue(vec![4, 5, 6]);
        assert!(q.first_enqueue.is_some());
        let _ = q.drain_all();
        assert!(q.first_enqueue.is_none());
        assert_eq!(q.submitted, 2);
        assert_eq!(q.applied, 0);
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;

    /// CSS cursor → winit 光标映射：与旧 skia glwindow setHoverCursor 同一张表。
    #[test]
    fn cursor_icon_mapping() {
        use winit::window::CursorIcon;
        assert_eq!(cursor_icon_for("pointer"), CursorIcon::Pointer);
        assert_eq!(cursor_icon_for("hand"), CursorIcon::Pointer); // 别名
        assert_eq!(cursor_icon_for("text"), CursorIcon::Text);
        assert_eq!(cursor_icon_for("crosshair"), CursorIcon::Crosshair);
        assert_eq!(cursor_icon_for("ew-resize"), CursorIcon::EwResize);
        assert_eq!(cursor_icon_for("col-resize"), CursorIcon::EwResize); // 别名
        assert_eq!(cursor_icon_for("ns-resize"), CursorIcon::NsResize);
        assert_eq!(cursor_icon_for("row-resize"), CursorIcon::NsResize); // 别名
                                                                         // default/auto/空/未识别 → Default 箭头
        assert_eq!(cursor_icon_for(""), CursorIcon::Default);
        assert_eq!(cursor_icon_for("default"), CursorIcon::Default);
        assert_eq!(cursor_icon_for("auto"), CursorIcon::Default);
        assert_eq!(cursor_icon_for("wait"), CursorIcon::Default);
        assert_eq!(cursor_icon_for("  Text  "), CursorIcon::Text); // 大小写+空白归一
    }

    /// 修饰键固定顺序串：翻译层按 contains 判断，顺序稳定可读。
    #[test]
    fn mods_string_order() {
        use winit::keyboard::ModifiersState;
        assert_eq!(mods_str(ModifiersState::empty()), "");
        assert_eq!(mods_str(ModifiersState::CONTROL), "ctrl");
        assert_eq!(mods_str(ModifiersState::SHIFT), "shift");
        assert_eq!(
            mods_str(ModifiersState::CONTROL | ModifiersState::SHIFT),
            "ctrl+shift"
        );
        assert_eq!(mods_str(ModifiersState::all()), "ctrl+shift+alt+super");
    }

    /// hiDPI 物理→逻辑坐标：scale=1 恒等（Linux/100% 屏行为不变），scale>1 时
    /// 物理坐标按倍率缩小，与绘制端 f.scale(scale) 的放大严格互逆。这是 Windows
    /// 高 DPI 下拉菜单命中错位的回归测试——即使沙箱只能跑 scale=1，也要锁住
    /// 转换公式本身，避免改回"物理坐标直接用"。
    #[test]
    fn physical_to_logical_hidpi() {
        // scale=1：物理=逻辑，恒等（回归保护：现有 scale=1 平台零变化）。
        assert_eq!(physical_to_logical(100.0, 250.0, 1.0), (100.0, 250.0));
        // scale=1.5（Windows 150%）：物理 300,450 → 逻辑 200,300。
        let (x, y) = physical_to_logical(300.0, 450.0, 1.5);
        assert!((x - 200.0).abs() < 1e-4 && (y - 300.0).abs() < 1e-4, "got ({x},{y})");
        // scale=1.25（Windows 125%）：物理 250,500 → 逻辑 200,400。
        let (x, y) = physical_to_logical(250.0, 500.0, 1.25);
        assert!((x - 200.0).abs() < 1e-4 && (y - 400.0).abs() < 1e-4, "got ({x},{y})");
        // 非法倍率（0/负）：钳到 1，不除零、不翻转坐标。
        assert_eq!(physical_to_logical(80.0, 90.0, 0.0), (80.0, 90.0));
        assert_eq!(physical_to_logical(80.0, 90.0, -2.0), (80.0, 90.0));
    }

    /// 键名提取：Named 键给变体名，字符键给字符，未识别空串。
    #[test]
    fn key_name_extraction() {
        use winit::keyboard::{Key, NamedKey};
        assert_eq!(key_name(&Key::Named(NamedKey::ArrowLeft)), "ArrowLeft");
        assert_eq!(key_name(&Key::Named(NamedKey::Home)), "Home");
        assert_eq!(key_name(&Key::Named(NamedKey::Backspace)), "Backspace");
        assert_eq!(key_name(&Key::Character("a".into())), "a");
        assert_eq!(key_name(&Key::Character("中".into())), "中");
    }

    /// 滚轮符号：winit y 正=向上滚，向下滚(y<0)必须转成正的 scroll delta
    /// （scroll-top 增大=看下方）。回归曾因漏取负导致向下滚 scroll-top 被夹在 0 滚不动。
    #[test]
    fn wheel_scroll_delta_direction() {
        assert!(wheel_to_scroll_delta(-3.0) > 0.0, "向下滚应产生正 delta");
        assert!(wheel_to_scroll_delta(3.0) < 0.0, "向上滚应产生负 delta");
        assert_eq!(wheel_to_scroll_delta(-1.0), 40.0);
        assert_eq!(wheel_to_scroll_delta(1.0), -40.0);
    }

    /// 原始输入事件 JSON：mods 为空省略语义（serde default），键序稳定可解析。
    #[test]
    fn input_json_shape() {
        let j = input_json("wheel", "", "", "", 1.0, -3.0, "");
        let v: serde_json::Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["kind"], "wheel");
        assert_eq!(v["x"], 1.0);
        assert_eq!(v["y"], -3.0);
        assert_eq!(v["mods"], "");
        let j2 = input_json("key", "", "down", "Left", 0.0, 0.0, "ctrl+shift");
        let v2: serde_json::Value = serde_json::from_str(&j2).unwrap();
        assert_eq!(v2["kind"], "key");
        assert_eq!(v2["event"], "down");
        assert_eq!(v2["text"], "Left");
        assert_eq!(v2["mods"], "ctrl+shift");
    }

    /// 剪贴板 C ABI（feature 默认开启）：get 返回堆串可 free；set 往返成功。
    /// 无头环境 arboard 可能因无显示服务失败——get 应返回合法串（失败时空），
    /// set 失败返回 -1 不 panic。
    #[test]
    fn clipboard_abi_roundtrip() {
        let ptr = gx_clipboard_get();
        assert!(!ptr.is_null());
        unsafe { gx_clipboard_free(ptr) };
        let text = CString::new("gx-clipboard-test").unwrap();
        let _ = gx_clipboard_set(text.as_ptr()); // 成功 0 / 无显示环境 -1，均不 panic
    }

    /// VSyncControl（P4.5）：模式码映射正确（0=Fifo 1=Mailbox 2=Immediate，
    /// 越界回退 Fifo）；gx_window_get_vsync 对空句柄返回 -1。
    #[test]
    fn vsync_mode_mapping() {
        assert!(matches!(vsync_mode(0), wgpu::PresentMode::Fifo));
        assert!(matches!(vsync_mode(1), wgpu::PresentMode::Mailbox));
        assert!(matches!(vsync_mode(2), wgpu::PresentMode::Immediate));
        assert!(matches!(vsync_mode(9), wgpu::PresentMode::Fifo));
        assert_eq!(gx_window_get_vsync(std::ptr::null_mut()), -1);
    }

    /// P4.6 present 线程化契约：Resize 消息携带新尺寸（pump 线程不跨线程写
    /// hub.config），apply_present_mode 写真相源并发 PresentMode 消息。
    /// 无渲染线程时用注入的 channel 捕获消息验证载荷——这是 resize 后画面
    /// 不再拉伸/裁剪的关键（旧实现发空 Resize，渲染线程按旧尺寸配置 surface）。
    #[test]
    fn present_hub_message_contract() {
        let hub = PresentHub::new();
        let (tx, rx) = std::sync::mpsc::channel::<PresentMsg>();
        *hub.tx.lock().unwrap() = Some(tx);

        hub.request_reconfigure(1280, 720);
        match rx.try_recv().expect("Resize 消息应已发出") {
            PresentMsg::Resize { width, height } => {
                assert_eq!((width, height), (1280, 720));
            }
            _ => panic!("request_reconfigure 应发 Resize"),
        }

        hub.apply_present_mode(wgpu::PresentMode::Mailbox);
        assert_eq!(
            hub.config.lock().unwrap().present_mode,
            wgpu::PresentMode::Mailbox
        );
        match rx.try_recv().expect("PresentMode 消息应已发出") {
            PresentMsg::PresentMode(m) => assert_eq!(m, wgpu::PresentMode::Mailbox),
            _ => panic!("apply_present_mode 应发 PresentMode"),
        }

        // 空闲时节流门不阻塞（busy=false 快速返回）。
        let t = std::time::Instant::now();
        hub.wait_present_idle();
        assert!(t.elapsed() < std::time::Duration::from_millis(50));
    }
}

#[cfg(test)]
mod ffi_guard_tests {
    // P2-4 回归：ffi_guard 必须把 panic 转成安全默认值，绝不跨 FFI 边界 unwind。
    #[test]
    fn panic_returns_default() {
        let v: i32 = ffi_guard!(-1, {
            panic!("simulated FFI panic");
        });
        assert_eq!(v, -1, "panic 后应返回默认值 -1，而非 abort/unwind");
    }

    #[test]
    fn normal_path_returns_value() {
        let v: i32 = ffi_guard!(-1, {
            let x = 2 + 3;
            x
        });
        assert_eq!(v, 5, "正常路径应返回函数体值");
    }

    #[test]
    fn early_return_inside_body() {
        // body 内 return 从闭包返回，语义等价。
        let v: i32 = ffi_guard!(-1, {
            if true {
                return 42;
            }
            0
        });
        assert_eq!(v, 42);
    }

    #[test]
    fn void_guard_swallows_panic() {
        ffi_guard!({
            panic!("simulated void FFI panic");
        });
        // 不 panic 即通过。
    }
}
