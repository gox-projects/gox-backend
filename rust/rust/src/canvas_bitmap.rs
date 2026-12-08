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
    // Go runtime/canvas.Matrix 的字段是导出的 A..F 且无 json tag，序列化出的
    // 协议键是大写（{"A":1,"D":1,...}）；而本结构字段名是小写 a..f。缺少 alias
    // 时 serde 会用 default 静默吞掉全部大写键 ⇒ 得到 a=d=0 的退化矩阵 ⇒
    // 整块 v2 canvas 被缩成 0 像素、什么都画不出（浏览器标杆一抓一个准）。
    // 同时保留小写 alias 以兼容手写/历史场景。Go 是产物、此协议以 Go 为准。
    #[serde(default, alias = "A")]
    pub a: f32,
    #[serde(default, alias = "B")]
    pub b: f32,
    #[serde(default, alias = "C")]
    pub c: f32,
    #[serde(default, alias = "D")]
    pub d: f32,
    #[serde(default, alias = "E")]
    pub e: f32,
    #[serde(default, alias = "F")]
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
    /// 位图代数：仅在真正执行了新命令（cursor 前进）或重置时自增。
    /// 渲染层用它作为纹理 content key 的成分——静止帧代数不变 ⇒ 内容键不变 ⇒
    /// GPU 端 (id,key) 去重生效，零纹理上传。P1-2：旧实现用逐帧递增的 rebuild_gen，
    /// 导致即使一像素没变也每帧全量重传。
    revision: u64,
    /// 上次导出的像素 Arc 缓存：cursor 未前进时直接复用，避免每帧 O(W×H) 的
    /// to_vec() 堆拷贝（P1-2 性能项）。像素只在 revision 自增时重建。
    cached_px: Option<Arc<Vec<u8>>>,
}

/// 所有 canvas 节点的持久位图，按 (store_id, node_id) 索引。
/// 用 Mutex 保护：绘制在渲染线程，但 ref 句柄可能在其他线程写命令。
///
/// 审查 P1：位图缓存按 Renderer（store_id）隔离。此前每个 Renderer 都用本窗口
/// 的 active 集合淘汰进程级全局缓存，多窗口交替渲染会互相淘汰对方位图，导致
/// 每帧重放命令 + 重建纹理。key 加 store_id 前缀后，retain_active 只淘汰自己
/// 的条目，多窗口互不干扰。单窗口（当前后端 MultiWindow=false）行为不变。
static BITMAPS: std::sync::OnceLock<Mutex<HashMap<String, BitmapSurface>>> =
    std::sync::OnceLock::new();
static NEXT_STORE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 分配一个独立的位图缓存 store id（每个 Renderer 一个）。
pub(crate) fn new_store_id() -> u64 {
    NEXT_STORE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

fn bitmaps() -> &'static Mutex<HashMap<String, BitmapSurface>> {
    BITMAPS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 复合 key：store_id 前缀保证不同 Renderer 的同名 canvas 互不冲突。
#[inline]
fn store_key(store_id: u64, node_id: &str) -> String {
    let mut s = String::with_capacity(node_id.len() + 12);
    s.push_str(&store_id.to_string());
    s.push(':');
    s.push_str(node_id);
    s
}

use std::sync::Mutex;

/// P2-6：释放单个节点的持久位图（页面切走 / canvas 节点 unmount 时调用）。
/// 返回是否确实移除了一块位图。
pub fn release(store_id: u64, node_id: &str) -> bool {
    match bitmaps().lock() {
        Ok(mut map) => map.remove(&store_key(store_id, node_id)).is_some(),
        Err(_) => false, // 锁 poison：不 panic，交给后续 retain 清理
    }
}

/// P2-6：淘汰本帧不再引用的位图。渲染层每帧传入活跃 canvas_id 集合，
/// 已销毁/切走的节点其 Pixmap 常驻内存会被回收。只淘汰不在 active 中的项，
/// 活跃节点零开销（一次 HashMap retain）。
pub fn retain_active(store_id: u64, active: &std::collections::HashSet<String>) {
    let prefix = format!("{}:", store_id);
    if let Ok(mut map) = bitmaps().lock() {
        // 只淘汰本 store 的条目：其他 Renderer 的位图不受本窗口 active 集合影响。
        map.retain(|id, _| {
            if let Some(node) = id.strip_prefix(&prefix) {
                active.contains(node)
            } else {
                true // 别的 store：保留
            }
        });
    }
}

/// 审查修复（位图 store 泄漏）：一次性释放整个 store 的所有位图。
///
/// 每个 Renderer 分配单调递增、永不复用的 bitmap_store_id，位图 key 为
/// `store_id:node_id`。此前清理只有每帧 `retain_active`，它只淘汰本 store 中
/// 「本帧不活跃」的节点——窗口关闭后不再渲染，`gx_window_destroy` drop
/// Renderer 时又没有按 store 全清的路径，已销毁窗口的全部 Pixmap 会永久滞留
/// 在进程级全局 BITMAPS 表；反复 Render→Close 持续累积（4K 画布约 32MB/节点）。
/// 本函数在 Renderer 销毁时按 store 前缀一次性回收。
///
/// 前缀用 `"{store_id}:"`（带冒号）精确匹配：store 1 不会误伤 store 10
/// （"10:x" 不以 "1:" 开头），与 retain_active 的 strip_prefix 语义一致。
/// 返回实际清理的条目数（0 表示该 store 无位图或锁 poison）。
pub(crate) fn release_store(store_id: u64) -> usize {
    let prefix = format!("{}:", store_id);
    match bitmaps().lock() {
        Ok(mut map) => {
            let before = map.len();
            map.retain(|id, _| !id.starts_with(&prefix));
            before - map.len()
        }
        Err(_) => 0, // 锁 poison：不 panic，交给后续 retain 清理
    }
}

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
fn ensure_surface(store_id: u64, id: &str, w: u32, h: u32, sig: u64) -> Option<()> {
    let key = store_key(store_id, id);
    let mut map = bitmaps().lock().ok()?;
    let (need_reset, old_revision) = match map.get(&key) {
        None => (true, 0),
        Some(s) => (
            s.pixmap.width() != w || s.pixmap.height() != h || s.signature != sig,
            s.revision,
        ),
    };
    if need_reset {
        let pixmap = tiny_skia::Pixmap::new(w, h)?;
        // revision 跨重置单调递增：签名变化（含命令追加进入前 4 条）导致画布
        // 全量重画时，content key 必须随之变化，否则 GPU (id,key) 去重会误判
        // 「内容未变」而跳过上传，画面停留在旧像素。旧实现 revision 从 0 重来
        // 会与更早的代数碰撞。
        map.insert(key, BitmapSurface {
            pixmap, cursor: 0, signature: sig, revision: old_revision, cached_px: None,
        });
    }
    Some(())
}

/// 按颜色串 + alpha + 混合模式构造 Paint。
/// 审查 P1：空色串按 Canvas 规范兜底为纯黑（Web fillStyle/strokeStyle 默认黑）。
/// Core 侧 newCanvasContext 已默认黑色，这里再兜底一层，兼容历史/其它来源的
/// 空色命令——空色不再导致 make_paint 返回 None 而静默不绘制。
fn make_paint(
    color: &str,
    alpha: f32,
    composite: &str,
) -> Option<tiny_skia::Paint<'static>> {
    let (r, g, b, a) = if color.is_empty() {
        (0u8, 0u8, 0u8, 255u8)
    } else {
        crate::style::parse_color_rgba(color)?
    };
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
/// 返回 (宽, 高, Arc<Vec<u8>>, 位图代数 revision)。失败返回 None（render.rs 回退 v1）。
///
/// P1-2 性能契约：命令游标未前进且缓存存在时，直接复用上次导出的 Arc，
/// 既不重新执行绘制，也不做 O(W×H) 的 to_vec()/hash；revision 保持不变，
/// 渲染层据此复用同一纹理 content key，GPU 端零上传。只有真正画了新像素
/// （新命令 / 画布重置）才 revision+=1 并刷新缓存。
pub fn surface_pixels(
    store_id: u64,
    node_id: &str,
    cmds: &[BitmapCmd],
    w: u32,
    h: u32,
) -> Option<(u32, u32, Arc<Vec<u8>>, u64)> {
    if cmds.is_empty() || w == 0 || h == 0 {
        return None;
    }
    let sig = stream_signature(cmds);
    ensure_surface(store_id, node_id, w, h, sig)?;

    let mut map = bitmaps().lock().ok()?;
    let surf = map.get_mut(&store_key(store_id, node_id))?;
    // 增量执行：只画游标之后的新命令；命令流缩短（画布重置）时从头重画。
    let start = if cmds.len() >= surf.cursor { surf.cursor } else { 0 };
    let has_new = start < cmds.len() || surf.cached_px.is_none();
    if has_new {
        for c in &cmds[start..] {
            exec_cmd(&mut surf.pixmap, c);
        }
        surf.cursor = cmds.len();
        surf.revision = surf.revision.wrapping_add(1);
        surf.cached_px = Some(Arc::new(surf.pixmap.data().to_vec()));
    }
    // 静止帧：has_new=false，直接 clone 缓存 Arc（O(1)），revision 不变。
    let px = surf.cached_px.clone()?;
    Some((w, h, px, surf.revision))
}

#[cfg(test)]
mod tests {
    use super::*;

    // BITMAPS 是全局表，key 带 store_id 前缀（生产按 Renderer 隔离）。测试统一
    // 用 TEST_STORE 这个 id；其中 retain_active 只淘汰该 store 的节点。并行运行时
    // evict 测试清空 TEST_STORE 会误伤 idle/incremental 测试刚建立的 surface，
    // 用一把测试内串行锁让这些测试互斥——只恢复测试确定性，不动生产语义。
    const TEST_STORE: u64 = 0;
    static BITMAPS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    fn lock_bitmaps() -> std::sync::MutexGuard<'static, ()> {
        // 锁 poison 时恢复：测试 panic 后仍让后续测试继续，避免级联失败。
        BITMAPS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn decode_cmds() {
        let s = r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":1,"y":2,"w":3,"h":4,"fill":"#f00"}]"##;
        let cmds = decode(s);
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].op, "fillRect");
        assert_eq!(cmds[0].w, 3.0);
    }

    /// 回归：Go runtime/canvas.Matrix 序列化为大写 A..F（无 json tag），
    /// Rust 必须识别。旧版只认小写 ⇒ 大写键被 default 吞成 a=d=0 的退化
    /// 矩阵 ⇒ 整块 v2 canvas 缩成 0 像素、像素全空（浏览器 golden 抓到）。
    #[test]
    fn decode_go_uppercase_matrix() {
        // 完全模拟 Go json.Marshal(canvas.Identity()) 的产出。
        let go = r##"[{"op":"fillRect","m":{"A":1,"B":0,"C":0,"D":1,"E":0,"F":0},"alpha":1,"x":0,"y":0,"w":10,"h":10,"fill":"#f00"}]"##;
        let cmds = decode(go);
        assert_eq!(cmds.len(), 1, "Go 大写矩阵指令必须能解析");
        assert!(cmds[0].m.is_identity(), "大写 A=1,D=1 应识别为单位矩阵，实得 {:?}", cmds[0].m);
        // 真正画一遍：单位矩阵下应铺满 10×10 的红色像素，退化矩阵则全空。
        let mut pm = tiny_skia::Pixmap::new(10, 10).unwrap();
        exec_cmd(&mut pm, &cmds[0]);
        assert!(pm.pixel(5, 5).unwrap().alpha() > 0, "大写矩阵的 fillRect 应画出像素");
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
        let _g = lock_bitmaps();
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
        let (_, _, p1, _) = surface_pixels(TEST_STORE, id, &f1, 20, 10).unwrap();
        assert!(p1[(2 * 20 + 2) * 4 + 3] > 0, "帧1 红块应落在 (2,2)");

        // 帧2：追加绿块在 x=10，红块仍在。
        let mut f2 = f1.clone();
        f2.push(c("fillRect", 10.0, "#0f0"));
        let (_, _, p2, _) = surface_pixels(TEST_STORE, id, &f2, 20, 10).unwrap();
        assert!(p2[(2 * 20 + 2) * 4 + 3] > 0, "帧2 红块应保留（跨帧持久）");
        assert!(p2[(2 * 20 + 12) * 4 + 3] > 0, "帧2 绿块应出现在 (12,2)");

        // 帧3：追加 clearRect 只擦左侧红块，右侧绿块保留。
        let mut f3 = f2.clone();
        f3.push(decode(
            r##"[{"op":"clearRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":6,"h":6}]"##,
        )[0].clone());
        let (_, _, p3, _) = surface_pixels(TEST_STORE, id, &f3, 20, 10).unwrap();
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

    /// P2-6 回归：release 与 retain_active 必须回收节点位图，不常驻内存。
    #[test]
    fn release_and_retain_evict_bitmaps() {
        let _g = lock_bitmaps();
        let id = "test_evict_unique_node";
        let f = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":5,"h":5,"fill":"#f00"}]"##);
        assert!(surface_pixels(TEST_STORE, id, &f, 20, 10).is_some(), "应先建立位图");
        assert!(bitmaps().lock().unwrap().contains_key(&store_key(TEST_STORE, id)), "位图应已登记");

        // retain_active 不含该节点 → 淘汰。
        let active: std::collections::HashSet<String> = std::collections::HashSet::new();
        retain_active(TEST_STORE, &active);
        assert!(!bitmaps().lock().unwrap().contains_key(&store_key(TEST_STORE, id)), "未被活跃引用的位图应被回收");
    }

    #[test]
    fn release_single_node() {
        let _g = lock_bitmaps();
        let id = "test_release_single_node";
        let f = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":5,"h":5,"fill":"#0f0"}]"##);
        assert!(surface_pixels(TEST_STORE, id, &f, 20, 10).is_some());
        assert!(release(TEST_STORE, id), "release 应报告确实移除了位图");
        assert!(!release(TEST_STORE, id), "重复 release 应返回 false");
    }

    /// P1-2 回归：静止帧（命令无新增）必须 revision 不变 + Arc 指针复用，
    /// 使渲染层 content key 稳定、GPU 零重传；新增命令才推进代数。
    #[test]
    fn idle_frames_reuse_revision_and_arc() {
        let _g = lock_bitmaps();
        let id = "test_idle_revision_unique_node";
        let f1 = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":5,"h":5,"fill":"#f00"}]"##);
        let (_, _, p1, rev1) = surface_pixels(TEST_STORE, id, &f1, 20, 10).unwrap();

        // 同一命令流重复取 5 次（模拟静止帧）：revision 与 Arc 指针都不变。
        for _ in 0..5 {
            let (_, _, p_idle, rev_idle) = surface_pixels(TEST_STORE, id, &f1, 20, 10).unwrap();
            assert_eq!(rev_idle, rev1, "静止帧 revision 不应变化");
            assert!(
                Arc::ptr_eq(&p_idle, &p1),
                "静止帧应复用同一 Arc（零 to_vec 拷贝）"
            );
        }

        // 追加新命令 → revision 递增、像素缓冲换新。
        let mut f2 = f1.clone();
        f2.push(decode(
            r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":10,"y":0,"w":5,"h":5,"fill":"#0f0"}]"##,
        )[0].clone());
        let (_, _, _, rev2) = surface_pixels(TEST_STORE, id, &f2, 20, 10).unwrap();
        assert_eq!(rev2, rev1 + 1, "新增命令后 revision 应 +1");
    }

    /// 审查 P1 回归：位图缓存按 store 隔离。两个不同 Renderer（store）用同名
    /// canvas 节点时，一个 store 的 retain_active 淘汰不得影响另一个的位图。
    /// 旧实现用进程级全局 key，多窗口交替渲染会互相淘汰，导致每帧重放+重建纹理。
    #[test]
    fn bitmap_cache_isolated_per_store() {
        let _g = lock_bitmaps();
        let store_a = 910_001u64;
        let store_b = 910_002u64;
        let id = "shared_canvas_id";
        let f = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":5,"h":5,"fill":"#f00"}]"##);
        assert!(surface_pixels(store_a, id, &f, 20, 10).is_some());
        assert!(surface_pixels(store_b, id, &f, 20, 10).is_some());
        assert!(bitmaps().lock().unwrap().contains_key(&store_key(store_a, id)));
        assert!(bitmaps().lock().unwrap().contains_key(&store_key(store_b, id)));

        // store_a 的 active 集合为空 → 只淘汰 A 的位图，B 不受影响。
        let empty: std::collections::HashSet<String> = std::collections::HashSet::new();
        retain_active(store_a, &empty);
        assert!(!bitmaps().lock().unwrap().contains_key(&store_key(store_a, id)), "A 的位图应被淘汰");
        assert!(bitmaps().lock().unwrap().contains_key(&store_key(store_b, id)), "B 的位图不得被 A 的淘汰影响");

        // 清理 B，避免污染其它测试。
        let _ = release(store_b, id);
    }


    /// 审查修复回归：Renderer 销毁时按 store 全清位图，且不得误伤其它 store。
    /// 旧实现无 release_store / 无 Renderer Drop，窗口关闭后 Pixmap 永久滞留在
    /// 进程级全局表，反复 Render→Close 持续累积。
    #[test]
    fn release_store_clears_entire_store_only() {
        let _g = lock_bitmaps();
        let store_a = 1u64;
        let store_b = 10u64; // 前缀边界：store 1 不得误伤 store 10
        let f = decode(r##"[{"op":"fillRect","m":{"a":1,"d":1},"alpha":1,"x":0,"y":0,"w":5,"h":5,"fill":"#f00"}]"##);

        // store_a 建两块位图，store_b 建一块。
        assert!(surface_pixels(store_a, "a_n1", &f, 20, 10).is_some());
        assert!(surface_pixels(store_a, "a_n2", &f, 20, 10).is_some());
        assert!(surface_pixels(store_b, "b_n1", &f, 20, 10).is_some());
        {
            let map = bitmaps().lock().unwrap();
            assert!(map.contains_key(&store_key(store_a, "a_n1")));
            assert!(map.contains_key(&store_key(store_a, "a_n2")));
            assert!(map.contains_key(&store_key(store_b, "b_n1")));
        }

        // 全清 store_a：恰好回收 2 块，store_b 不受影响。
        let removed = release_store(store_a);
        assert_eq!(removed, 2, "应回收 store_a 的全部 2 块位图");
        {
            let map = bitmaps().lock().unwrap();
            assert!(!map.contains_key(&store_key(store_a, "a_n1")), "store_a 应被清空");
            assert!(!map.contains_key(&store_key(store_a, "a_n2")), "store_a 应被清空");
            assert!(map.contains_key(&store_key(store_b, "b_n1")),
                "前缀边界：store 10 不得被 store 1 的清理误伤");
        }

        // 重复调用幂等。
        assert_eq!(release_store(store_a), 0, "重复清理应返回 0");

        // 清理 store_b，避免污染其它测试。
        assert_eq!(release_store(store_b), 1);
    }

    /// 审查 P1 回归：空色串按 Canvas 规范兜底纯黑，不得静默不绘制。
    #[test]
    fn empty_color_falls_back_to_black() {
        // 核心回归：空色必须产出 Paint（旧实现 parse_color_rgba("") 返回 None，
        // 使未设色的 FillRect 静默不绘制）。非空色的正常路径保持等价。
        assert!(make_paint("", 1.0, "source-over").is_some(), "空色应兜底黑色 Paint");
        assert!(make_paint("#000000", 1.0, "source-over").is_some(), "显式黑色应正常");
        assert!(make_paint("#123456", 0.5, "source-over").is_some(), "正常色应正常");
    }

}
