//! 绘制指令域（BACKEND_ARCHITECTURE_V2 阶段 3 第二步：scene/layout/paint 分离）。
//! DisplayList::from_scene = Taffy 布局 + 绘制指令编译（Retained mirror → Layout
//! → Display List 管线的 layout/paint 段）；浮层/滚动条/裁剪/文本绘制计划等
//! 指令域辅助。GPU 渲染执行见 render.rs（Renderer），场景镜像见 scene.rs。

use crate::binprotocol::NodeType;
use crate::util::*;
use glyphon::Buffer;
#[cfg(test)]
use glyphon::{FontSystem, Metrics};
use std::hash::Hash;

// 与 Skia 后端 backend/skia/overlay.go 完全一致的语义：所有约定走 props 全量透传，
// gx-role 标记浮层角色，gx-anchor 引用锚点 id，gx-placement/gx-offset 定位。

pub(crate) fn gx_role(n: &crate::scene::SceneNode) -> &str {
    n.props
        .get("gx-role")
        .map(|s| s.trim().to_ascii_lowercase())
        .map(|s| match s.as_str() {
            // tooltip 与 popover 共用同一套锚点浮层定位/脱流/分层绘制协议；
            // 二者差异仅在「是否带 scrim / pointer-events」，由各自模板自行声明。
            // 归一化为 popover 让 Tooltip / TimePicker 菜单浮层脱离 flex 文档流、按 gx-anchor 定位。
            "popover" | "tooltip" | "timepicker-menu" => "popover",
            "modal" => "modal",
            "portal" => "portal",
            "scrim" => "scrim",
            _ => "",
        })
        .unwrap_or("")
}
pub(crate) fn is_overlay(n: &crate::scene::SceneNode) -> bool {
    matches!(gx_role(n), "popover" | "modal" | "portal" | "scrim")
}
pub(crate) fn is_popover(n: &crate::scene::SceneNode) -> bool {
    gx_role(n) == "popover"
}
pub(crate) fn is_modal(n: &crate::scene::SceneNode) -> bool {
    gx_role(n) == "modal"
}
pub(crate) fn is_portal(n: &crate::scene::SceneNode) -> bool {
    gx_role(n) == "portal"
}
pub(crate) fn is_scrim(n: &crate::scene::SceneNode) -> bool {
    gx_role(n) == "scrim"
}
/// 浮层坐标覆盖表的身份 key：GRX3 帧所有节点的字符串 id 都是空串
/// （整数身份走 nid），若用 id 做 key 会让 scrim/modal/portal 全部落到
/// 同一个 "" 槽互相覆盖——表现为遮罩起点错位到面板、浮层文字挤在一起。
/// 因此整数身份优先，字符串 id 仅作 GRX1/测试的兜底。
fn ov_key(n: &crate::scene::SceneNode) -> String {
    if n.nid != 0 {
        format!("n{}", n.nid)
    } else {
        format!("s{}", n.id)
    }
}
/// 内容型浮层（非遮罩）：统一在 scrim 之后绘制。
pub(crate) fn is_content_overlay(n: &crate::scene::SceneNode) -> bool {
    is_popover(n) || is_modal(n) || is_portal(n)
}

/// 视口居中浮层左上角（与 Skia placeCentered 对齐）。
pub(crate) fn place_centered(pw: f32, ph: f32, avail_w: f32, avail_h: f32) -> (f32, f32) {
    let pw = pw.min(avail_w);
    let ph = ph.min(avail_h);
    (
        ((avail_w - pw) / 2.0).max(0.0),
        ((avail_h - ph) / 2.0).max(0.0),
    )
}

/// 浮层定位结果：side(bottom/top) + align(start/center/end)。
pub(crate) fn parse_placement(s: &str) -> (&'static str, &'static str) {
    let lower = s.trim().to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('-').collect();
    let side = match parts.first().copied() {
        Some("top") => "top",
        _ => "bottom",
    };
    let align = match parts.get(1).copied() {
        Some("center") => "center",
        Some("end") => "end",
        _ => "start",
    };
    (side, align)
}

/// 计算浮层左上角绝对坐标，空间不足时翻转（与 Skia placeOverlay 对齐）。
pub(crate) fn place_overlay(
    ax: f32,
    ay: f32,
    aw: f32,
    ah: f32,
    pw: f32,
    ph: f32,
    placement: &str,
    offset: f32,
    avail_w: f32,
    avail_h: f32,
) -> (f32, f32) {
    let (side, align) = parse_placement(placement);
    let below = ay + ah + offset + ph <= avail_h;
    let above = ay - offset - ph >= 0.0;
    let side = if side == "bottom" && !below && above {
        "top"
    } else if side == "top" && !above && below {
        "bottom"
    } else {
        side
    };
    let mut y = if side == "top" {
        ay - offset - ph
    } else {
        ay + ah + offset
    };
    if y < 0.0 {
        y = 0.0;
    }
    if y + ph > avail_h && ph <= avail_h {
        y = avail_h - ph;
    }

    let end_x = ax + aw - pw;
    let mut x = match align {
        "center" => ax + (aw - pw) / 2.0,
        "end" => end_x,
        _ => ax,
    };
    if x < 0.0 {
        if align == "end" && ax >= 0.0 {
            x = ax;
        } else {
            x = 0.0;
        }
    } else if x + pw > avail_w {
        if align == "start" && end_x >= 0.0 {
            x = end_x;
        } else {
            x = avail_w - pw;
        }
    }
    (x, y)
}

/// 展开一个节点的可见子节点（Fragment 透明摊平），与 build/emit 顺序一致。
pub(crate) fn flat_children<'a>(
    n: &'a crate::scene::SceneNode,
    out: &mut Vec<&'a crate::scene::SceneNode>,
) {
    for c in &n.children {
        if c.typ == NodeType::Fragment {
            flat_children(c, out);
        } else {
            out.push(c);
        }
    }
}

/// 节点身份字符串（video/canvas 等字符串 key 的低频通道）：GRX3 帧 id 为空，
/// 回退 nid 十进制；GRX1/旧帧优先 id 原串。
pub(crate) fn node_id_str(n: &crate::scene::SceneNode) -> String {
    if !n.id.is_empty() {
        n.id.clone()
    } else {
        n.nid.to_string()
    }
}

/// 把统一语义的 CSS linear-gradient 归一化成 GPU 渐变模型（方向向量 +
/// 0..1 色标）。角度换算对齐 CSS：0°=向上，90°=向右，180°=向下；渐变线
/// 穿过盒子中心，长度取盒子在渐变方向上的投影（与 Go
/// paintGradientBackgroundShader / GPU shader 同算法，GPU 端按 quad 宽高
/// 自行求 len，这里只负责方向与色标）。
pub(crate) fn gradient_model(
    g: &crate::text_effects::LinearGradient,
    box_w: f32,
    box_h: f32,
) -> Option<gx_gpu::Grad> {
    if box_w <= 0.0 || box_h <= 0.0 || g.stops.is_empty() {
        return None;
    }
    let (dx, dy) = gx_gpu::css_angle_to_dir(g.angle);
    // ch 边界型色段无百分比：按最大 end_ch 归一化，保持相对位置。
    let max_ch = g.stops.last().map(|x| x.end_ch.max(1)).unwrap_or(1) as f32;
    let stops: Vec<[f32; 5]> = g
        .stops
        .iter()
        .map(|s| {
            let pos = s.offset.unwrap_or_else(|| s.end_ch as f32 / max_ch);
            [
                pos.clamp(0.0, 1.0),
                s.color.0 as f32,
                s.color.1 as f32,
                s.color.2 as f32,
                s.color.3 as f32,
            ]
        })
        .collect();
    Some(gx_gpu::Grad { dx, dy, stops })
}

/// object-fit：把 iw×ih 源映射进 (rx,ry,rw,rh)（与旧 draw_image_fit_impl
/// 同算法）。返回 (dst_rect, uv_window)。fill 铺满；contain 完整放入；
/// cover 铺满并溢出盒外（溢出部分由祖先 scissor 裁剪，与旧实现一致）。
pub(crate) fn fit_rect(
    iw: f32,
    ih: f32,
    fit: ObjectFit,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
) -> ([f32; 4], [f32; 4]) {
    if iw <= 0.0 || ih <= 0.0 || rw <= 0.0 || rh <= 0.0 {
        return ([0.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0]);
    }
    if fit == ObjectFit::Fill {
        return ([rx, ry, rw, rh], [0.0, 0.0, iw, ih]);
    }
    let ar = iw / ih;
    let bar = rw / rh;
    let (dx, dy, dw, dh) = if fit == ObjectFit::Contain {
        if ar > bar {
            (rx, ry + (rh - rw / ar) / 2.0, rw, rw / ar)
        } else {
            (rx + (rw - rh * ar) / 2.0, ry, rh * ar, rh)
        }
    } else {
        // Cover
        if ar > bar {
            (rx + (rw - rh * ar) / 2.0, ry, rh * ar, rh)
        } else {
            (rx, ry + (rh - rw / ar) / 2.0, rw, rw / ar)
        }
    };
    ([dx, dy, dw, dh], [0.0, 0.0, iw, ih])
}

/// canvas 指令列表的内容哈希（逻辑纹理键——emit 每帧重新 decode 产生新
/// Arc，指针不稳定；内容哈希保证同一指令串跨帧拿到同一纹理 id）。
/// 按 rune 区间 [start,end) 计算文本的像素 x 范围，口径与 measure_text 一致
/// （ASCII 0.56em、其余 1em）。用于选区背景矩形定位。
pub(crate) fn selection_px_range(text: &str, start: usize, end: usize, size: f32) -> (f32, f32) {
    let mut x0 = 0.0;
    let mut x1 = 0.0;
    for (i, ch) in text.chars().enumerate() {
        let w = if ch.is_ascii() { 0.56 } else { 1.0 } * size;
        if i < start {
            x0 += w;
        }
        if i < end {
            x1 += w;
        }
    }
    (x0, x1)
}

// ---------- DisplayList ----------

/// 裁剪矩形（画布绝对坐标）；None 表示不裁剪。
pub(crate) type ClipRect = Option<(f32, f32, f32, f32)>; // x, y, w, h

/// 两个裁剪矩形求交；None 视作无限大。
pub(crate) fn clip_intersect(a: ClipRect, b: ClipRect) -> ClipRect {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some((ax, ay, aw, ah)), Some((bx, by, bw, bh))) => {
            let x = ax.max(bx);
            let y = ay.max(by);
            let r = (ax + aw).min(bx + bw);
            let bot = (ay + ah).min(by + bh);
            if r > x && bot > y {
                Some((x, y, r - x, bot - y))
            } else {
                Some((x, y, 0.0, 0.0))
            }
        }
    }
}

/// 矩形是否被裁剪完全剔除。
pub(crate) fn clip_rejects(c: ClipRect, x: f32, y: f32, w: f32, h: f32) -> bool {
    match c {
        None => false,
        Some((cx, cy, cw, ch)) => x > cx + cw || x + w < cx || y > cy + ch || y + h < cy,
    }
}

/// 矩形与裁剪矩形求交，返回交集 (x,y,w,h)；完全在外返回 None。
pub(crate) fn clip_rect_xywh(
    c: ClipRect,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> Option<(f32, f32, f32, f32)> {
    match c {
        None => Some((x, y, w, h)),
        Some((cx, cy, cw, ch)) => {
            let nx = x.max(cx);
            let ny = y.max(cy);
            let nr = (x + w).min(cx + cw);
            let nb = (y + h).min(cy + ch);
            if nr > nx && nb > ny {
                Some((nx, ny, nr - nx, nb - ny))
            } else {
                None
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct TextDraw {
    /// 稳定整数节点身份（GRX3 nid 直传）：作为字形缓存 key，滚动时同一
    /// item 的 nid 不变，使未变文本的字形 buffer 可跨帧复用（只 shape
    /// 新增/变化项）。u64 key 免去每帧 String clone/hash。
    pub(crate) id: u64,
    pub(crate) text: String,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) size: f32,
    pub(crate) color: (u8, u8, u8),
    pub(crate) clip: ClipRect,
    /// 统一 TextEffects 解析出的渐变着色分段（文本, RGB）。
    /// 空表示普通单色文字，走 default_color 快路径；非空走 glyphon 富文本 span。
    pub(crate) spans: Vec<(String, (u8, u8, u8))>,
    /// 三端统一 selection 协议解析出的选区；None 表示该文本无选区。
    pub(crate) selection: Option<SelectionDraw>,
    /// font-family 解析出的族名；None 表示默认 SansSerif。
    pub(crate) family: Option<String>,
    /// font-weight 数值（100..900）；None 表示默认字重。纳入 text_sig：
    /// 字重影响字形选择，必须重新 shape。
    pub(crate) weight: Option<u32>,
    /// line-height（像素，0=默认 1.35×size）：Metrics.line_height 决定行盒内基线。
    pub(crate) line_height: f32,
    /// opacity（含声明式动画采样后的值）用于文字 alpha，1.0 为不透明。
    pub(crate) alpha: f32,
    /// 多行文本（已按 wrap_text 折行、join "\n"）的对齐方式：0=left,1=center,2=right。
    /// 仅 multiline=true 时由 glyphon 逐行 set_align；单行仍走 x 的 dx 平移。
    pub(crate) align: u8,
    /// 文本已被预折行（含 \n）：绘制端须关闭 glyphon 自动折行并按行对齐。
    pub(crate) multiline: bool,
    /// text-decoration:line-through（CSS 继承 / RN textDecorationLine）：渲染时叠加横线。
    pub(crate) strikethrough: bool,
    /// text-decoration:underline（CSS 继承 / RN textDecorationLine）：渲染时叠加下划线。
    /// IME 组字态 preedit span 依赖此标记显示临时串下划线。
    pub(crate) underline: bool,
    /// letter-spacing 字间距（像素，0=无间距）。cosmic-text Attrs 以 EM 为单位，
    /// 绘制端换算成 px/size；纳入 text_sig 触发重新 shape。
    pub(crate) letter_spacing: f32,
}

/// object-fit：图片如何映射进布局盒（与 Skia 端 image.go 语义一致）。
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum ObjectFit {
    Fill,
    Contain,
    Cover,
}

impl ObjectFit {
    pub(crate) fn parse(s: Option<&str>) -> Self {
        match s.unwrap_or("").trim().to_ascii_lowercase().as_str() {
            "contain" => ObjectFit::Contain,
            "cover" => ObjectFit::Cover,
            _ => ObjectFit::Fill,
        }
    }
}

/// 选区绘制指令（三端统一 selection 协议的 Rust 侧表示）。
/// rgb 为 &::selection 的 color（覆盖选中字形前景），bg 为背景色含 alpha；
/// range 为 selection-range 的 rune 半开区间 [start,end)。
#[derive(Clone, Debug)]
pub(crate) struct SelectionDraw {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) bg: (u8, u8, u8, u8),
    pub(crate) color: Option<(u8, u8, u8)>,
}

/// 从节点标量 props 解析 selection 协议：&::selection JSON 子表 + selection-range。
/// 两者缺一不可；range 非法返回 None（无选区）。JSON 用 serde_json，解析失败静默回退。
pub(crate) fn parse_selection(
    props: &std::collections::HashMap<String, String>,
) -> Option<SelectionDraw> {
    let range = props.get("selection-range")?.trim();
    let (a, b) = range.split_once(|c| c == ':' || c == ',')?;
    let start: usize = a.trim().parse().ok()?;
    let end: usize = b.trim().parse().ok()?;
    if end <= start {
        return None;
    }
    let raw = props.get("&::selection")?;
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let bg_s = v.get("bg").and_then(|x| x.as_str()).unwrap_or("");
    let color_s = v.get("color").and_then(|x| x.as_str()).unwrap_or("");
    let bg = crate::style::parse_color_rgba(bg_s)?;
    let color = crate::style::parse_color_rgba(color_s).map(|(r, g, b, _)| (r, g, b));
    Some(SelectionDraw {
        start,
        end,
        bg,
        color,
    })
}

/// 单条文本的内容签名：字形 buffer 取决于 (内容, 字号, 着色分段)，与坐标无关。
/// 缓存按 node_id 索引，同一 ID 签名不变即可复用其 buffer。
/// 渐变分段纳入签名：颜色/分界变化时重排 span，但坐标滚动不影响签名。
pub(crate) fn text_sig(t: &TextDraw) -> String {
    let mut s = String::with_capacity(t.text.len() + 16);
    s.push_str(&t.text);
    s.push('@');
    s.push_str(&format!("{:.2}", t.size));
    // 审查 P1：行高必须纳入签名。缓存对象是完整的 cosmic-text Buffer，创建时
    // Metrics::new(size, lh) 含行高；若仅改 line-height 而签名不变，会命中旧
    // Buffer（旧 Metrics），行盒基线不更新。旧注释"行高不影响字形可省略"是
    // 把"缓存字形轮廓"误当成"缓存 Buffer"——这里缓存的是后者，故必须包含。
    s.push_str(&format!("@lh{:.2}", t.line_height));
    // 字体族变化需重新 shape（等宽/比例字形的字形与度量不同）。
    if let Some(f) = &t.family {
        s.push_str(&format!("@fam{}", f));
    }
    // 字重影响字形选择，纳入签名。
    if let Some(wgt) = t.weight {
        s.push_str(&format!("@w{}", wgt));
    }
    // 多行对齐写入 buffer.lines[].align，改变时需重新 shape（折行后 text 已含
    // \n，但同一折行文本改 align 时 text 不变，必须靠签名区分）。
    if t.multiline {
        s.push_str(&format!("@a{}", t.align));
    }
    // letter-spacing 改变 glyph 位置，纳入签名避免缓存复用导致间距不生效。
    if t.letter_spacing != 0.0 {
        s.push_str(&format!("@ls{:.2}", t.letter_spacing));
    }
    if !t.spans.is_empty() {
        s.push('@');
        for (seg, c) in &t.spans {
            s.push_str(seg);
            s.push_str(&format!(":{:02x}{:02x}{:02x};", c.0, c.1, c.2));
        }
    }
    // 选区前景色改变字形着色，纳入签名以触发重排；背景色不影响字形可省略。
    if let Some(sel) = &t.selection {
        if let Some((r, g, b)) = sel.color {
            s.push_str(&format!(
                "@sel{}:{}:{:02x}{:02x}{:02x}",
                sel.start, sel.end, r, g, b
            ));
        }
    }
    s
}

/// 按稳定 node_id 缓存的字形条目：签名变了才需要重新 shape。
#[derive(Clone)]
pub(crate) struct GlyphEntry {
    pub(crate) sig: String,
    /// Arc 共享：prepare 产出 FrameText 载荷时按引用克隆进每帧文本载荷
    /// （P4.7 文本随帧走），缓存与通道载荷廉价共享同一份 shaped Buffer。
    pub(crate) buffer: std::sync::Arc<Buffer>,
    /// 逐 grapheme cluster 的命中表（相对文本起点的 x 边界 + 每 cluster 起始 rune 列），
    /// 与 buffer 同源。由 shaping 时顺带导出，供点击时二分出「点到第几个字」的 rune 列。
    /// 空表表示未测量（如测试占位），命中时回退旧路径。
    pub(crate) cluster_hit: crate::util::ClusterHitTable,
}

/// 字形增量复用计划（纯逻辑，便于单测）：
/// 返回本帧需要重新 shape 的文本下标，以及需要从缓存淘汰的 node_id。
/// - 当前文本的 id 不在缓存，或签名变化 → 需要 shape（新增项 / 内容变化）
/// - 缓存里有但当前帧不再出现 → 淘汰（滚出视口的项）
pub(crate) fn plan_glyphs(
    texts: &[TextDraw],
    cache: &std::collections::HashMap<u64, GlyphEntry>,
) -> (Vec<usize>, Vec<u64>) {
    let mut shaped = Vec::new();
    let mut live = std::collections::HashSet::with_capacity(texts.len());
    for (i, t) in texts.iter().enumerate() {
        live.insert(t.id);
        let sig = text_sig(t);
        let hit = cache.get(&t.id).map(|e| e.sig == sig).unwrap_or(false);
        if !hit {
            shaped.push(i);
        }
    }
    let evicted = cache
        .keys()
        .filter(|id| !live.contains(*id))
        .copied()
        .collect();
    (shaped, evicted)
}

#[derive(Clone)]
pub(crate) struct ShapeDraw {
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) bg: (u8, u8, u8),
    pub(crate) bg_present: bool,
    /// 通用 CSS linear-gradient 背景（无 gradient-text 标记时作用于容器本身）。
    /// 与文字渐变互斥：带 gradient-text 的 div 其渐变只裁剪到文字，不画背景。
    pub(crate) bg_gradient: Option<crate::text_effects::LinearGradient>,
    pub(crate) radius: f32,
    /// corner-style=continuous：Apple 连续圆角（superellipse 指数 1.38）。
    /// 绘制时经 GpuFrame::quad_ex 传 1.38；默认 false 保持 quarter circle。
    pub(crate) continuous: bool,
    /// 四角独立圆角 [TL,TR,BR,BL]（CSS/RN borderTopLeftRadius 等）。
    /// Some 表示该节点声明了逐角圆角；绘制端当前以 max(四角) 作统一半径近似
    /// （gx_gpu SDF 只吃单 r），Web/Skia 端为原生逐角。保留字段供协议一致与单测断言。
    pub(crate) corners: Option<[f32; 4]>,
    /// 描边色（含 alpha）与线宽。CSS border 可为半透明高光（如 #ffffff14），
    /// alpha 必须保留并在 draw 时乘入，否则发丝高光被画成纯白实线。
    pub(crate) border: Option<((u8, u8, u8, u8), f32)>,
    /// 单边边框（RN 列表分隔线 borderBottomWidth:0.5 + borderColor）。
    /// 索引 0..3 = top/right/bottom/left，每项是 (RGBA, width)；width=0 表示该边不画。
    /// Some 时与统一 border 互斥（逐边矩形代替统一 stroke）。
    pub(crate) edges: Option<[((u8, u8, u8, u8), f32); 4]>,
    pub(crate) shadow: Option<crate::style::BoxShadow>,
    pub(crate) clip: ClipRect,
    /// img 原语：解码后的图片 + object-fit；None 表示普通矩形。
    pub(crate) img: Option<(std::sync::Arc<tiny_skia::Pixmap>, ObjectFit)>,
    /// CSS 背景图：解码后的 pixmap + size/position/repeat 参数；None 表示无背景图。
    pub(crate) bg_image: Option<(
        std::sync::Arc<tiny_skia::Pixmap>,
        crate::background::BgSize,
        crate::background::BgPosition,
        crate::background::BgRepeat,
    )>,
    /// canvas 原语 v1：命令式 Op 列表（全量重放）；None 表示无 v1 指令。
    pub(crate) canvas: Option<std::sync::Arc<Vec<crate::canvas::CanvasOp>>>,
    /// canvas 原语 v2：位图命令流（增量 + 变换/混合/局部擦除）；None 表示无 v2 指令。
    /// render 阶段 v2 优先、失败回退 v1，保证不黑屏。
    pub(crate) canvas_cmds: Option<std::sync::Arc<Vec<crate::canvas_bitmap::BitmapCmd>>>,
    /// canvas 节点 ID：位图缓冲按此索引（持久纹理的 key）。
    pub(crate) canvas_id: String,
    /// opacity（含声明式动画采样后的值）用于背景 alpha，1.0 为不透明。
    pub(crate) alpha: f32,
    /// video 原语：ffmpeg 解码的当前帧；None 表示普通节点/无帧。
    pub(crate) video: Option<std::sync::Arc<crate::video::VideoFrame>>,
    /// video 节点 ID（用于取帧）；普通节点为空。
    pub(crate) video_id: String,
    /// transform:rotate 角度（度，顺时针；0=未旋转）。绘制时由 GPU/CPU 后端绕中心旋转。
    pub(crate) rotate: f32,
    /// transform:translateX/translateY（像素，右/下为正）。构建 GPUFrame 时烘焙进几何。
    pub(crate) translate_x: f32,
    pub(crate) translate_y: f32,
    /// transform:scale 等比缩放（默认 1）。构建 GPUFrame 时绕盒中心烘焙进几何。
    pub(crate) scale: f32,
    /// transform:scaleX/scaleY 非等比分量（默认 1）。与 scale 相乘后烘焙进几何。
    pub(crate) scale_x: f32,
    pub(crate) scale_y: f32,
}

/// text-decoration:line-through 的删除线矩形（覆盖文字内容宽度，x-height 中线）。
/// 作为普通 ShapeDraw 参与绘制，复用 quad 管线，无需改 GPU pass。
fn strikethrough_shape(x: f32, baseline_y: f32, width: f32, font_size: f32, color: (u8, u8, u8), alpha: f32, clip: ClipRect) -> ShapeDraw {
    let strike_y = baseline_y - font_size * 0.28;
    let strike_h = (font_size * 0.06).max(1.0);
    ShapeDraw {
        x,
        y: strike_y,
        w: width,
        h: strike_h,
        bg: color,
        bg_present: true,
        bg_gradient: None,
        radius: 0.0,
        continuous: false,
        corners: None,
        border: None,
        edges: None,
        shadow: None,
        clip,
        img: None,
        bg_image: None,
        canvas: None,
        canvas_cmds: None,
        canvas_id: String::new(),
        alpha,
        video: None,
        video_id: String::new(),
        rotate: 0.0,
        translate_x: 0.0,
        translate_y: 0.0,
        scale: 1.0,
        scale_x: 1.0,
        scale_y: 1.0,
    }
}

/// text-decoration:underline 的下划线矩形（覆盖文字内容宽度，基线下方）。
/// 与删除线共用 quad 管线，位置在 baseline 之下、留出少量 offset 避免贴字形。
fn underline_shape(x: f32, baseline_y: f32, width: f32, font_size: f32, color: (u8, u8, u8), alpha: f32, clip: ClipRect) -> ShapeDraw {
    let under_y = baseline_y + font_size * 0.08;
    let under_h = (font_size * 0.06).max(1.0);
    ShapeDraw {
        x,
        y: under_y,
        w: width,
        h: under_h,
        bg: color,
        bg_present: true,
        bg_gradient: None,
        radius: 0.0,
        continuous: false,
        corners: None,
        border: None,
        edges: None,
        shadow: None,
        clip,
        img: None,
        bg_image: None,
        canvas: None,
        canvas_cmds: None,
        canvas_id: String::new(),
        alpha,
        video: None,
        video_id: String::new(),
        rotate: 0.0,
        translate_x: 0.0,
        translate_y: 0.0,
        scale: 1.0,
        scale_x: 1.0,
        scale_y: 1.0,
    }
}

/// 单个节点的滚动相关元数据（overflow / class），供滚轮路由按 nid 查询。
#[derive(Clone, Debug, Default)]
pub(crate) struct ScrollNodeMeta {
    pub(crate) overflow: String,
    pub(crate) class: String,
}

/// 递归收集场景树里每个 nid 的滚动元数据与父链接。
/// `parent[nid] = 父 nid`（根节点父为 0）。纯函数式的遍历，便于滚轮路由
/// 在不持有 scene 借用时判定祖先关系。
pub(crate) fn collect_scroll_meta(
    node: &crate::scene::SceneNode,
    parent_nid: u64,
    meta: &mut std::collections::HashMap<u64, ScrollNodeMeta>,
    parent: &mut std::collections::HashMap<u64, u64>,
) {
    meta.insert(
        node.nid,
        ScrollNodeMeta {
            overflow: node
                .props
                .get("overflow")
                .map(|s| s.trim().to_ascii_lowercase())
                .unwrap_or_default(),
            class: node.props.get("class").cloned().unwrap_or_default(),
        },
    );
    parent.insert(node.nid, parent_nid);
    for c in &node.children {
        collect_scroll_meta(c, node.nid, meta, parent);
    }
}

/// 由全节点布局盒判定光标下最近的可滚动容器，并算出最大滚动量。
///
/// `boxes` 为 (x, y, w, h, nid) 的**未滚动布局坐标**（node_boxes），
/// `meta` / `parent` 由 `collect_scroll_meta` 收集。返回
/// `(container_nid, box_y, box_h, max_scroll)`。
///
/// 关键：命中判定用 node_boxes 而非 hitboxes——overflow 容器多是无 `on*` 事件
/// 的 div，根本没有 hitbox；旧实现靠 hitbox 找容器永远失败，滚轮无反应。
pub(crate) fn scroll_geometry_from_boxes(
    boxes: &[(f32, f32, f32, f32, u64)],
    meta: &std::collections::HashMap<u64, ScrollNodeMeta>,
    parent: &std::collections::HashMap<u64, u64>,
    x: f32,
    y: f32,
) -> Option<(u64, f32, f32, f32)> {
    // 1) 光标下所有可滚动容器中，取面积最小者（最内层）。
    let mut best: Option<(f32, u64, f32, f32, f32, f32)> = None; // area,nid,x,y,w,h
    for &(bx, by, bw, bh, nid) in boxes {
        if bw <= 0.0 || bh <= 0.0 {
            continue;
        }
        if x < bx || x > bx + bw || y < by || y > by + bh {
            continue;
        }
        let m = match meta.get(&nid) {
            Some(m) => m,
            None => continue,
        };
        if m.overflow != "auto" && m.overflow != "scroll" {
            continue;
        }
        // 编辑器滚动走 Go 翻译层（EditorScrollLines 信号），不在此处理。
        if m.class.contains("gx-editor") {
            continue;
        }
        let area = bw * bh;
        if best.map_or(true, |(ba, _, _, _, _, _)| area < ba) {
            best = Some((area, nid, bx, by, bw, bh));
        }
    }
    let (_, container_nid, bx, by, bw, bh) = best?;
    // 2) 内容总高：容器子树内所有节点盒的最大底边（node_boxes 未施加滚动偏移）。
    let is_descendant = |nid: u64| -> bool {
        let mut cur = nid;
        let mut guard = 0usize;
        while cur != 0 && guard < 4096 {
            if cur == container_nid {
                return true;
            }
            cur = parent.get(&cur).copied().unwrap_or(0);
            guard += 1;
        }
        false
    };
    let mut max_bottom = by + bh;
    for &(nx, ny, nw, nh, nid) in boxes {
        if nw <= 0.0 || nh <= 0.0 || nid == container_nid {
            continue;
        }
        if is_descendant(nid) && ny + nh > max_bottom {
            max_bottom = ny + nh;
        }
    }
    let max_scroll = (max_bottom - by - bh).max(0.0);
    let _ = bx;
    Some((container_nid, by, bh, max_scroll))
}

/// 苹果风格滚动条的几何（overlay，不占布局；画在容器右内侧）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ScrollBar {
    /// track 左上角与尺寸（track 覆盖整个容器高度，宽 TRACK_W）
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) track_h: f32,
    /// thumb 顶与高
    pub(crate) thumb_y: f32,
    pub(crate) thumb_h: f32,
    /// 透明度 0..1（淡入淡出由 render 阶段按滚动活动度驱动）
    pub(crate) alpha: f32,
}

/// macOS 滚动条常量：细、圆头、半透明、overlay。
pub(crate) const SB_TRACK_W: f32 = 8.0; // track 宽
pub(crate) const SB_THUMB_MIN: f32 = 32.0; // thumb 最小高度

/// 由容器几何与内容高度算滚动条。内容未溢出返回 None（不显示）。
/// 纯函数，便于单测。
pub(crate) fn scrollbar_geometry(
    cx: f32,
    cy: f32,
    cw: f32,
    ch: f32,
    content_h: f32,
    scroll_top: f32,
    alpha: f32,
) -> Option<ScrollBar> {
    let max_scroll = content_h - ch;
    if max_scroll <= 0.5 || ch <= 0.0 || cw <= 0.0 {
        return None; // 内容未溢出：不显示滚动条
    }
    let thumb_h = SB_THUMB_MIN.max(ch * ch / content_h).min(ch);
    let travel = ch - thumb_h; // thumb 可移动的垂直距离
    let st = scroll_top.max(0.0).min(max_scroll);
    let thumb_y = cy + travel * (st / max_scroll);
    // track 贴在容器右内侧，留 2px 边距；thumb 与 track 同宽、居中。
    Some(ScrollBar {
        x: cx + cw - SB_TRACK_W - 2.0,
        y: cy,
        track_h: ch,
        thumb_y,
        thumb_h,
        alpha: alpha.max(0.0).min(1.0),
    })
}

/// 单个子树 emit 产出的指令段（DisplayList 各通道的区间快照）。
/// emit 缓存（layout::EmitCache）的存储单元；签名相等 ⇔ 段等价。
#[derive(Clone)]
pub(crate) struct NodeCmds {
    pub(crate) shapes: Vec<ShapeDraw>,
    pub(crate) texts: Vec<TextDraw>,
    /// 子树内相对索引的绘制命令段（Quad/Text 的索引以本段 shapes/texts 起点为 0）。
    /// 重放时由 append_cmds 平移到目标 DisplayList 的全局下标。
    pub(crate) commands: Vec<PaintCommand>,
    pub(crate) hitboxes: Vec<(f32, f32, f32, f32, u64, String, bool, ClipRect, String)>,
    pub(crate) svg_hits: Vec<SvgHitRegion>,
    pub(crate) inputs: Vec<(f32, f32, f32, f32, u64)>,
    pub(crate) scrollbars: Vec<ScrollBar>,
    pub(crate) measured: Vec<(u64, f32, f32)>,
}

/// 把缓存的指令段按原通道顺序追加进 DisplayList（段复用路径的全部工作）。
/// commands 段存的是相对索引，此处按当前各池长度平移到全局下标后追加——
/// 保证缓存命中路径产出的 Paint Order 与全量 emit 逐命令一致。
pub(crate) fn append_cmds(dl: &mut DisplayList, c: &NodeCmds) {
    let shape_base = dl.shapes.len();
    let text_base = dl.texts.len();
    for cmd in &c.commands {
        let shifted = match *cmd {
            PaintCommand::Quad(i) => PaintCommand::Quad(shape_base + i),
            PaintCommand::Text(i) => PaintCommand::Text(text_base + i),
            PaintCommand::LayerEnd => PaintCommand::LayerEnd,
        };
        dl.commands.push(shifted);
    }
    dl.shapes.extend(c.shapes.iter().cloned());
    dl.texts.extend(c.texts.iter().cloned());
    dl.hitboxes.extend(c.hitboxes.iter().cloned());
    dl.svg_hits.extend(c.svg_hits.iter().cloned());
    dl.inputs.extend(c.inputs.iter().cloned());
    dl.scrollbars.extend(c.scrollbars.iter().cloned());
    dl.measured.extend(c.measured.iter().cloned());
}

/// 缓存命中且节点坐标相对缓存时发生平移时的段追加：与 append_cmds 逐字段等价，
/// 但把所有"绝对坐标"字段平移 (dx,dy)。用于滚动/位移帧——子树内容未变，
/// 只是整体挪了位置，无需全量 emit。
///
/// 平移的字段：ShapeDraw(x,y)、TextDraw(x,y)、hitbox(x,y)、svg_hit(x,y)、
/// input(x,y)。**不平移** clip（祖先 overflow 视口矩形，滚动时不变）、
/// measured（仅尺寸）、scrollbar（由容器的 scroll-top 单独驱动，且其所在容器
/// 因 scroll-top 变化签名会失效、本段不会命中缓存）。
/// text 的渐变分段/选区是字符索引、shadow/gradient 相对 rect，随 x,y 自动跟随。
pub(crate) fn append_cmds_shifted(dl: &mut DisplayList, c: &NodeCmds, dx: f32, dy: f32) {
    let shape_base = dl.shapes.len();
    let text_base = dl.texts.len();
    for cmd in &c.commands {
        let shifted = match *cmd {
            PaintCommand::Quad(i) => PaintCommand::Quad(shape_base + i),
            PaintCommand::Text(i) => PaintCommand::Text(text_base + i),
            PaintCommand::LayerEnd => PaintCommand::LayerEnd,
        };
        dl.commands.push(shifted);
    }
    for s in &c.shapes {
        let mut s = s.clone();
        s.x += dx;
        s.y += dy;
        dl.shapes.push(s);
    }
    for t in &c.texts {
        let mut t = t.clone();
        t.x += dx;
        t.y += dy;
        dl.texts.push(t);
    }
    for &(x, y, w, h, nid, ref ev, ov, clip, ref cursor) in &c.hitboxes {
        dl.hitboxes.push((x + dx, y + dy, w, h, nid, ev.clone(), ov, clip, cursor.clone()));
    }
    for s in &c.svg_hits {
        let mut s = s.clone();
        s.x += dx;
        s.y += dy;
        dl.svg_hits.push(s);
    }
    for &(x, y, w, h, nid) in &c.inputs {
        dl.inputs.push((x + dx, y + dy, w, h, nid));
    }
    dl.scrollbars.extend(c.scrollbars.iter().cloned());
    dl.measured.extend(c.measured.iter().cloned());
}

/// emit 继承推导会读取的 props 键（emit 缓存签名的「继承滚动哈希」白名单）。
/// 覆盖：颜色/字号链（color/font-size）、TextInherit::derive 输入
/// （font-weight/weight/text-align/line-height/white-space，与
/// style::font_weight_from_props 的 font-weight/weight 双键一致）、文本渐变
/// 解析（gradient-text/background-clip/-webkit-background-clip/bg/background/
/// background-image，与 text_effects::TextEffects::from_props 一致）、
/// selection 协议（&::selection/selection-range）、font-family，以及影响
/// 子树裁剪基准与滚动偏移语义的 overflow。任何新增继承语义键必须同步维护。
const EMIT_INHERIT_PROPS: &[&str] = &[
    "color",
    "font-size",
    "font-weight",
    "weight",
    "text-align",
    "line-height",
    "white-space",
    "text-decoration",
    "text-decoration-line",
    "gradient-text",
    "background-clip",
    "-webkit-background-clip",
    "bg",
    "background",
    "background-image",
    "&::selection",
    "selection-range",
    "font-family",
    "overflow",
    "overflow-x",
    "overflow-y",
    "word-break",
    "overflow-wrap",
    "word-wrap",
    "text-overflow",
    "line-clamp",
];

/// 裁剪矩形的哈希摘要（emit 缓存签名用：裁剪变化必须使子树缓存失效）。
pub(crate) fn clip_hash(c: ClipRect) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hh = std::collections::hash_map::DefaultHasher::new();
    match c {
        None => 0u8.hash(&mut hh),
        Some((x, y, w, h)) => {
            1u8.hash(&mut hh);
            x.to_bits().hash(&mut hh);
            y.to_bits().hash(&mut hh);
            w.to_bits().hash(&mut hh);
            h.to_bits().hash(&mut hh);
        }
    }
    hh.finish()
}

/// 节点对外传播给子树的裁剪矩形（overflow 容器求交，其余继承）。
/// emit 与 emit 缓存签名遍历共用的单一来源，防止两处逻辑漂移。
pub(crate) fn child_clip_of(
    node: &crate::scene::SceneNode,
    parent_clip: ClipRect,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> ClipRect {
    let st = crate::style::parse_style(node);
    if node.typ == NodeType::Div && st.overflow.clips_any() {
        clip_intersect(parent_clip, Some((x, y, w, h)))
    } else {
        parent_clip
    }
}

/// sticky 坐标修正：把滚动后的自然位置 (x,y) clamp 到最近 overflow 祖先的
/// 视口（parent_clip）内，按 inset 指定的边吸附。inset 为 NaN(auto) 的边不吸附。
/// 与 Skia 端 layout.go 的 sticky 逻辑严格对齐。
///
/// parent_clip 是继承来的裁剪矩形，恰好就是 sticky 要吸附的滚动视口；无
/// overflow 祖先时退化为 relative（不吸附）。调用方必须让 emit 缓存签名
/// 也走本函数，否则签名不含 sticky 偏移、命中旧槽会画在未吸附的位置。
/// 无父包含块约束的入口（保留给既有单元测试与纯视口场景）。
fn sticky_adjust(
    st: &crate::style::Style,
    parent_clip: ClipRect,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> (f32, f32) {
    sticky_adjust_cb(st, parent_clip, None, x, y, w, h)
}

/// CSS Positioned Layout：sticky 先按 inset 吸附到最近 overflow 视口，再被
/// 直接父包含块 cb 夹住（元素不得超出父块内容区）。cb 为 None 时退化为仅视口
/// 吸附。cb 是随滚动移动后的父内容盒（overflow 容器取滚动内容底），因此 sticky
/// 滚到父块末尾会随父块离开视口，而不是无限钉在视口边缘。
fn sticky_adjust_cb(
    st: &crate::style::Style,
    parent_clip: ClipRect,
    cb: ClipRect,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> (f32, f32) {
    if st.position != crate::style::Position::Sticky {
        return (x, y);
    }
    let (cx, cy, cw, ch) = match parent_clip {
        Some(c) => c,
        None => return (x, y),
    };
    let inset = st.inset; // [top, right, bottom, left]，NaN = auto
    let mut nx = x;
    let mut ny = y;
    // 垂直：top 吸附到视口顶 + 偏移；bottom 吸附到视口底 - 偏移 - 自身高。
    let mut lo_y = if inset[0].is_nan() { f32::NEG_INFINITY } else { cy + inset[0] };
    let mut hi_y = if inset[2].is_nan() { f32::INFINITY } else { cy + ch - inset[2] - h };
    if let Some((bx, by, bw, bh)) = cb {
        // 父包含块：元素顶 ∈ [父顶, 父底 - 自身高]。
        if by > lo_y { lo_y = by; }
        if by + bh - h < hi_y { hi_y = by + bh - h; }
    }
    if lo_y > hi_y {
        if let Some((_bx, by, _bw, bh)) = cb {
            // 约束冲突：以父块为硬边界（Skia 端同口径）。
            lo_y = by;
            hi_y = by + bh - h;
            if lo_y > hi_y { lo_y = hi_y; }
        } else {
            lo_y = hi_y; // 视口装不下时以 bottom 为准，避免来回跳
        }
    }
    ny = ny.max(lo_y).min(hi_y);
    // 水平：left 吸附到视口左 + 偏移；right 吸附到视口右 - 偏移 - 自身宽。
    let mut lo_x = if inset[3].is_nan() { f32::NEG_INFINITY } else { cx + inset[3] };
    let mut hi_x = if inset[1].is_nan() { f32::INFINITY } else { cx + cw - inset[1] - w };
    if let Some((bx, by, bw, bh)) = cb {
        if bx > lo_x { lo_x = bx; }
        if bx + bw - w < hi_x { hi_x = bx + bw - w; }
        let _ = (by, bh);
    }
    if lo_x > hi_x {
        if let Some((bx, _by, bw, _bh)) = cb {
            lo_x = bx;
            hi_x = bx + bw - w;
            if lo_x > hi_x { lo_x = hi_x; }
        } else {
            lo_x = hi_x;
        }
    }
    nx = nx.max(lo_x).min(hi_x);
    (nx, ny)
}

/// SVG 精确拾取区：img 节点 src 为 SVG 且带交互事件时登记。
/// ID 图按 dpr=1 栅格化（与视觉图一致），点击逻辑坐标经 object-fit 逆映射后读像素。
#[derive(Clone)]
pub(crate) struct SvgHitRegion {
    pub(crate) nid: u64,
    /// 布局盒（逻辑坐标）
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    pub(crate) fit: ObjectFit,
    /// ID 图（含 color→id 表），按 src 缓存复用。
    pub(crate) pick: std::sync::Arc<crate::svg_pick::SvgPickMap>,
}

/// 统一绘制序列中的一条命令——Paint Order 的单一表达。
///
/// 只持有指向 `DisplayList.shapes` / `texts` 数据池的索引，**不复制绘制数据本体**：
/// shapes/texts 是按类型分组的数据池（命中测试、CPUI 桥接、inspector 仍按类型检索），
/// commands 则是它们按真实绘制顺序交错的视图。二者一一对应，N 个 Quad 命令恰好覆盖
/// 全部 shapes、N 个 Text 命令恰好覆盖全部 texts。
///
/// `LayerEnd` 标记 emit 一遍（主树 / scrim / 浮层）结束的位置，语义等价于旧的
/// layer_ends 边界，但作为命令流内建项，后续 Scheduler 可直接按它切段，无需平行数组。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaintCommand {
    /// 一个矩形/图片/canvas/video 图元，索引进 `DisplayList.shapes`。
    Quad(usize),
    /// 一段文字，索引进 `DisplayList.texts`。
    Text(usize),
    /// 一遍 emit 的结束边界（层标记）。绘制端据此切分 quad→text 交替段。
    LayerEnd,
}

pub(crate) struct DisplayList {
    pub(crate) shapes: Vec<ShapeDraw>,
    pub(crate) texts: Vec<TextDraw>,
    /// 统一绘制序列：emit 遍历顺序交错的 Quad/Text/LayerEnd。
    /// 是 Paint Order 的单一权威；渲染 Scheduler 阶段 1b 起按此序列执行。
    pub(crate) commands: Vec<PaintCommand>,
    /// 绘制分层边界：emit 三遍（主树 / scrim / 浮层内容）各自结束后的 shape 累计
    /// 数与 text 累计数。绘制端据此按层交替画 shapes→texts——上层面板的 quad
    /// 画在下层文字之后，天然遮挡，不再需要给下层文字打覆盖掩码。两个数组
    /// 等长（层数，通常 3），末项等于 shapes/texts 的总长度。
    pub(crate) shape_layer_ends: Vec<usize>,
    pub(crate) text_layer_ends: Vec<usize>,
    /// 布局回流：每个节点的 (nid, w, h)，emit 时按 Taffy 结果收集，
    /// 渲染后经 eventCb 送回 Host（JSON 边界转字符串），供虚拟列表等
    /// 组件按 node_id 订阅实测高度。
    pub(crate) measured: Vec<(u64, f32, f32)>,
    /// 需要显示滚动条的容器几何（由 emit 计算内容高度后生成）
    pub(crate) scrollbars: Vec<ScrollBar>,
    /// (x, y, w, h, nid, event, is_overlay, clip)
    // 第 9 元素是节点 cursor 属性（CSS cursor 样式，宿主消费）。
    pub(crate) hitboxes: Vec<(f32, f32, f32, f32, u64, String, bool, ClipRect, String)>,
    /// SVG 元素的精确拾取区（ID 颜色缓冲）；命中时读像素反查 data-path-id。
    pub(crate) svg_hits: Vec<SvgHitRegion>,
    /// (x, y, w, h, nid)
    pub(crate) inputs: Vec<(f32, f32, f32, f32, u64)>,
    /// 全节点布局盒 (x, y, w, h, nid)：scan 全树遍历收集（含无事件的静态
    /// div/span）。供 E2E 调试导出（gx_window_debug_info）做几何反查——
    /// hitboxes 只登记带 on* 事件的交互节点，编辑器行等静态节点拿不到。
    pub(crate) node_boxes: Vec<(f32, f32, f32, f32, u64)>,
    /// 与 node_boxes 平行的盒模型（nid → padding/border/margin），供 inspector
    /// 在选中节点时画分层色块。padding/border 取 taffy 解析后的绝对像素，
    /// margin 从 props 解析。独立于 node_boxes 元组，避免扰动既有消费者。
    pub(crate) node_box_models: Vec<(u64, crate::inspector_overlay::BoxModel)>,
}

impl Clone for DisplayList {
    fn clone(&self) -> Self {
        Self {
            shapes: self.shapes.clone(),
            texts: self.texts.clone(),
            commands: self.commands.clone(),
            shape_layer_ends: self.shape_layer_ends.clone(),
            text_layer_ends: self.text_layer_ends.clone(),
            measured: self.measured.clone(),
            scrollbars: self.scrollbars.clone(),
            hitboxes: self.hitboxes.clone(),
            svg_hits: self.svg_hits.clone(),
            inputs: self.inputs.clone(),
            node_boxes: self.node_boxes.clone(),
            node_box_models: self.node_box_models.clone(),
        }
    }
}

impl DisplayList {
    pub(crate) fn new() -> Self {
        DisplayList {
            shapes: vec![],
            texts: vec![],
            commands: vec![],
            shape_layer_ends: vec![],
            text_layer_ends: vec![],
            measured: vec![],
            scrollbars: vec![],
            hitboxes: vec![],
            svg_hits: vec![],
            inputs: vec![],
            node_boxes: vec![],
            node_box_models: vec![],
        }
    }
    /// 把镜像场景树编译成绘制指令。
    /// 布局交给 Taffy 0.5（完整 Flexbox 引擎）——
    /// 支持完整的 justify-content / align-items / gap / flex-wrap，
    /// 组件包装层（Fragment）摊平为透明节点，文本节点用 measure 回调测宽。
    /// 根节点的 size 设为窗口尺寸，因此 align-items:center 有确定参照。
    pub(crate) fn from_scene(
        root: &crate::scene::SceneNode,
        avail_w: f32,
        avail_h: f32,
        cache: &mut crate::layout::LayoutCache,
    ) -> Self {
        use taffy::prelude::*;

        let mut dl = DisplayList {
            shapes: vec![],
            texts: vec![],
            commands: vec![],
            shape_layer_ends: vec![],
            text_layer_ends: vec![],
            measured: vec![],
            scrollbars: vec![],
            hitboxes: vec![],
            svg_hits: vec![],
            inputs: vec![],
            node_boxes: vec![],
            node_box_models: vec![],
        };

        // video 原语：先从场景树收集所有 video 节点的播放意图，同步解码器进程。
        // 必须在 emit 取帧之前调用，保证本帧拿到的是最新同步状态。
        fn collect_videos(
            n: &crate::scene::SceneNode,
            out: &mut Vec<(String, crate::video::VideoSpec)>,
        ) {
            // 先判定是否 video 再取 id：绝大多数节点不是 video，避免每帧
            // 为全树每个节点无条件 clone id / nid.to_string（热路径零分配）。
            if !n.kind.eq_ignore_ascii_case("video") {
                for c in &n.children {
                    collect_videos(c, out);
                }
                return;
            }
            let vid = if !n.id.is_empty() {
                n.id.clone()
            } else if n.nid != 0 {
                n.nid.to_string()
            } else {
                String::new()
            };
            if !vid.is_empty() {
                let g = |k: &str| n.props.get(k).map(|s| s.as_str()).unwrap_or("");
                let truthy = |k: &str| matches!(g(k), "true" | "1");
                out.push((
                    vid,
                    crate::video::VideoSpec {
                        src: g("src").to_string(),
                        playback_id: g("playback-id").to_string(),
                        seek: g("seek-to").to_string(),
                        playing: truthy("playing"),
                        autoplay: truthy("autoplay"),
                        loop_: truthy("loop"),
                        muted: truthy("muted"),
                        volume: crate::video::parse_volume(g("volume")),
                        rate: crate::video::parse_rate(g("playback-rate")),
                    },
                ));
            }
            for c in &n.children {
                collect_videos(c, out);
            }
        }
        let mut vspecs = Vec::new();
        collect_videos(root, &mut vspecs);
        crate::video::sync(&vspecs);

        // audio 原语：与 video 同构，收集 audio 节点的播放意图并同步播放器进程。
        fn collect_audios(
            n: &crate::scene::SceneNode,
            out: &mut Vec<(String, crate::audio::AudioSpec)>,
        ) {
            if !n.kind.eq_ignore_ascii_case("audio") {
                for c in &n.children { collect_audios(c, out); }
                return;
            }
            let aid = if !n.id.is_empty() {
                n.id.clone()
            } else if n.nid != 0 {
                n.nid.to_string()
            } else {
                String::new()
            };
            if !aid.is_empty() {
                let g = |k: &str| n.props.get(k).map(|s| s.as_str()).unwrap_or("");
                let truthy = |k: &str| matches!(g(k), "true" | "1");
                out.push((
                    aid,
                    crate::audio::AudioSpec {
                        src: g("src").to_string(),
                        playback_id: g("playback-id").to_string(),
                        seek: g("seek-to").to_string(),
                        playing: truthy("playing"),
                        autoplay: truthy("autoplay"),
                        loop_: truthy("loop"),
                        muted: truthy("muted"),
                        volume: crate::audio::parse_volume(g("volume")),
                        rate: crate::audio::parse_rate(g("playback-rate")),
                    },
                ));
            }
            for c in &n.children { collect_audios(c, out); }
        }
        let mut aspecs = Vec::new();
        collect_audios(root, &mut aspecs);
        crate::audio::sync(&aspecs);

        // ---- 布局缓存（layout.rs）：签名命中复用上帧 Taffy 树，跳过 build+compute ----
        let sig = crate::layout::layout_signature(root, avail_w, avail_h);
        if cache.sig == sig && cache.tree.is_some() {
            cache.reuses += 1;
        }

        fn dir_of(s: &str) -> FlexDirection {
            match s {
                "row" => FlexDirection::Row,
                "row-reverse" => FlexDirection::RowReverse,
                "column-reverse" => FlexDirection::ColumnReverse,
                _ => FlexDirection::Column,
            }
        }
        fn align_of(s: Option<&str>) -> Option<AlignItems> {
            match s.unwrap_or("") {
                "center" => Some(AlignItems::Center),
                "flex-end" | "end" => Some(AlignItems::FlexEnd),
                "flex-start" | "start" => Some(AlignItems::FlexStart),
                "stretch" => Some(AlignItems::Stretch),
                _ => None,
            }
        }
        fn justify_of(s: Option<&str>) -> Option<JustifyContent> {
            match s.unwrap_or("") {
                "center" => Some(JustifyContent::Center),
                "flex-end" | "end" => Some(JustifyContent::FlexEnd),
                "space-between" => Some(JustifyContent::SpaceBetween),
                "space-around" => Some(JustifyContent::SpaceAround),
                "space-evenly" => Some(JustifyContent::SpaceEvenly),
                "flex-start" | "start" => Some(JustifyContent::FlexStart),
                _ => None,
            }
        }
        fn wrap_of(s: Option<&str>) -> FlexWrap {
            match s.unwrap_or("").trim().to_ascii_lowercase().as_str() {
                "wrap" => FlexWrap::Wrap,
                "wrap-reverse" => FlexWrap::WrapReverse,
                _ => FlexWrap::NoWrap,
            }
        }
        fn align_content_of(s: Option<&str>) -> Option<AlignContent> {
            match s.unwrap_or("").trim().to_ascii_lowercase().as_str() {
                "center" => Some(AlignContent::Center),
                "flex-start" | "start" => Some(AlignContent::FlexStart),
                "flex-end" | "end" => Some(AlignContent::FlexEnd),
                "space-between" => Some(AlignContent::SpaceBetween),
                "space-around" => Some(AlignContent::SpaceAround),
                "space-evenly" => Some(AlignContent::SpaceEvenly),
                "stretch" => Some(AlignContent::Stretch),
                _ => None,
            }
        }

        // 把可见子节点摊平（Fragment 透明），记录 (Taffy 节点, 原 SceneNode 引用)。
        // 同时收集节点的绘制属性，布局算完后统一生成 DisplayList。
        // scan/emit 阶段只读布局；build 阶段直接传 &mut TaffyTree。
        struct BuildCtx<'a> {
            taffy: &'a TaffyTree<TextMeasure>,
        }

        /// 文本相关继承链（CSS 继承语义）：字重 / text-align / line-height(px) /
        /// white-space 折叠。build（测量）与 emit（绘制）共用同一份继承口径。
        #[derive(Clone, Copy)]
        struct TextInherit {
            weight: Option<u32>,
            align: u8,
            line_h: f32,
            collapse_ws: bool,
            /// pre-line：折叠行内空白但保留 \n。
            preserve_nl: bool,
            /// white-space:nowrap|pre → 不自动折行（CSS 继承属性）。
            nowrap: bool,
            /// text-decoration:line-through（CSS 继承 / RN textDecorationLine）。
            strikethrough: bool,
            /// text-decoration:underline（CSS 继承 / RN textDecorationLine）。
            underline: bool,
            /// letter-spacing 字间距（像素，CSS 继承属性）。绘制端换算成 EM 传给 cosmic-text。
            letter_spacing: f32,
            /// 超长英文单词是否逐字硬断（word-break / overflow-wrap，CSS 继承属性）。
            long_word_break: crate::wrap::LongWordBreak,
            /// text-overflow:ellipsis（CSS 继承属性）：单行溢出时截断+省略号。
            ellipsis: bool,
            /// line-clamp 行数（CSS -webkit-line-clamp，0=不限）。
            line_clamp: usize,
        }

        impl TextInherit {
            /// 根默认值对齐 CSS/Web 初始值。关键：`collapse_ws=true` 对齐
            /// `white-space:normal`（浏览器默认折叠连续空白）。未声明 white-space
            /// 的文本（绝大多数 UI 文案）因此与 Web 一致；需要保留缩进/连续空格的
            /// 编辑器场景应显式声明 `white-space:pre-wrap`（CSS 标准做法）。
            fn default() -> Self {
                Self {
                    weight: None,
                    align: 0,
                    line_h: 0.0,
                    collapse_ws: true,
                    preserve_nl: false,
                    nowrap: false,
                    strikethrough: false,
                    underline: false,
                    letter_spacing: 0.0,
                    long_word_break: crate::wrap::LongWordBreak::Keep,
                    ellipsis: false,
                    line_clamp: 0,
                }
            }

            /// 节点自身 props 覆盖继承值（font-weight/text-align/line-height/
            /// white-space 均为 CSS 继承属性）。
            fn derive(
                props: &std::collections::HashMap<String, String>,
                size: f32,
                parent: Self,
            ) -> Self {
                let line_h = props
                    .get("line-height")
                    .and_then(|s| {
                        let (f, px) = crate::style::line_height_of(s);
                        if f > 0.0 {
                            Some(f * size)
                        } else if px > 0.0 {
                            Some(px)
                        } else {
                            None
                        }
                    })
                    .or(if parent.line_h > 0.0 {
                        Some(parent.line_h)
                    } else {
                        None
                    })
                    .unwrap_or(0.0);
                // letter-spacing：CSS 继承属性，RN letterSpacing 数值(px)。解析支持纯数值与 px 后缀。
                let letter_spacing = props
                    .get("letter-spacing")
                    .and_then(|s| crate::style::parse_px(s))
                    .unwrap_or(parent.letter_spacing);
                // word-break / overflow-wrap（含 word-wrap 别名）均为 CSS 继承属性，
                // 任一声明 Break 则允许硬断；全部声明但都非 Break 则 Keep；未声明继承父。
                let declared_lwb = ["word-break", "overflow-wrap", "word-wrap"]
                    .iter()
                    .filter_map(|k| props.get(*k).and_then(|s| crate::style::long_word_break_of(s)));
                let long_word_break = if declared_lwb.clone().any(|b| b) {
                    crate::wrap::LongWordBreak::Break
                } else if declared_lwb.count() > 0 {
                    crate::wrap::LongWordBreak::Keep
                } else {
                    parent.long_word_break
                };
                Self {
                    weight: crate::style::font_weight_from_props(props).or(parent.weight),
                    align: props
                        .get("text-align")
                        .map(|s| crate::style::text_align_of(s))
                        .unwrap_or(parent.align),
                    letter_spacing,
                    line_h,
                    collapse_ws: props
                        .get("white-space")
                        .map(|s| crate::style::white_space_collapses(s))
                        .unwrap_or(parent.collapse_ws),
                    preserve_nl: props
                        .get("white-space")
                        .map(|s| s.trim().eq_ignore_ascii_case("pre-line"))
                        .unwrap_or(parent.preserve_nl),
                    nowrap: props
                        .get("white-space")
                        .map(|s| crate::style::white_space_nowrap(s))
                        .unwrap_or(parent.nowrap),
                    long_word_break,
                    ellipsis: props
                        .get("text-overflow")
                        .map(|s| crate::style::text_overflow_ellipsis(s))
                        .unwrap_or(parent.ellipsis),
                    // line-clamp 虽非 CSS 继承属性，但约束容器内文本布局，需沿
                    // GX 文本继承链传给子文本节点（否则容器内文字拿不到行数上限）。
                    line_clamp: props
                        .get("line-clamp")
                        .map(|s| crate::style::line_clamp_of(s))
                        .unwrap_or(parent.line_clamp),
                    // text-decoration / text-decoration-line（含 RN textDecorationLine）
                    // 为 CSS 继承属性；父节点声明时子节点继承。
                    strikethrough: ["text-decoration", "text-decoration-line"]
                        .iter()
                        .find_map(|k| props.get(*k))
                        .map(|s| crate::style::has_strikethrough_str(s))
                        .unwrap_or(parent.strikethrough),
                    underline: ["text-decoration", "text-decoration-line"]
                        .iter()
                        .find_map(|k| props.get(*k))
                        .map(|s| crate::style::has_underline_str(s))
                        .unwrap_or(parent.underline),
                }
            }
        }

        // 与 Web 端 isFlexLayoutKey 同口径：节点带 flex 布局意图属性时才是 flex 容器。
        // 不带这些属性的容器在 Web 上是 block 布局（子节点按显式尺寸排布、不伸缩）；
        // Taffy 无原生 block 模式、用 flex-direction:column 模拟，故这类容器的子节点
        // flex_shrink 必须为 0，否则显式 height 的子节点会被父容器高度压缩。
        // 浏览器 golden 抓到的真 bug：200×40 父容器里的 100×100 border-radius:50%
        // 头像被压成胶囊，单测只覆盖头像作根节点的情况故漏掉。
        fn is_flex_container(node: &crate::scene::SceneNode) -> bool {
            const FLEX_KEYS: &[&str] = &[
                "flex-direction", "flex-wrap", "justify-content", "align-items",
                "align-content", "gap", "row-gap", "column-gap", "flex-grow", "flex-shrink",
            ];
            FLEX_KEYS.iter().any(|k| {
                node.props
                    .get(*k)
                    .map(|v| !v.trim().is_empty())
                    .unwrap_or(false)
            })
        }

        fn build(
            taffy: &mut TaffyTree<TextMeasure>,
            node: &crate::scene::SceneNode,
            is_root: bool,
            parent_scrollable: bool,
            parent_is_flex: bool,
            inherited_color: (u8, u8, u8),
            inherited_size: f32,
            avail_w: f32,
            avail_h: f32,
            tinh: TextInherit,
        ) -> taffy::NodeId {
            let p = |k: &str| node.props.get(k).map(|s| s.as_str());
            let color = p("color").map(parse_color).unwrap_or(inherited_color);
            let size = p("font-size").and_then(parse_px).unwrap_or(inherited_size);
            let my_tinh = TextInherit::derive(&node.props, size, tinh);

            if node.typ == NodeType::Text {
                let mut ts = Style::default();
                // overflow 容器的子树不参与压缩，否则内容被压进视口、永不溢出，
                // 滚动与滚动条都失效（标准滚动容器语义：子项 flex-shrink:0）。
                // 同理：非 flex 容器（Web 侧 block 布局）的子节点也不应被压缩。
                if parent_scrollable || !parent_is_flex {
                    ts.flex_shrink = 0.0;
                }
                // 文字节点自身的 position:absolute + inset（left/top/right/bottom）
                // 与容器同口径解析：过去 Text 分支用默认 Style（Relative）直接建叶，
                // inset 全被忽略，浮层/胶囊内 absolute 文字落在父容器流原点。
                // 注意不含 gx-role 浮层：popover/modal 由容器级第二遍按锚点定位。
                let tst = crate::style::parse_style(node);
                if tst.position == crate::style::Position::Absolute {
                    ts.position = Position::Absolute;
                    let i = tst.inset;
                    if !i[0].is_nan() {
                        ts.inset.top = length(i[0]);
                    }
                    if !i[1].is_nan() {
                        ts.inset.right = length(i[1]);
                    }
                    if !i[2].is_nan() {
                        ts.inset.bottom = length(i[2]);
                    }
                    if !i[3].is_nan() {
                        ts.inset.left = length(i[3]);
                    }
                }
                // white-space:normal/nowrap/pre-line 与绘制端同口径折叠空白。
                let text = if my_tinh.preserve_nl {
                    crate::style::collapse_whitespace_keep_newlines(&node.text)
                } else if my_tinh.collapse_ws {
                    crate::style::collapse_whitespace(&node.text)
                } else {
                    node.text.clone()
                };
                return taffy
                    .new_leaf_with_context(
                        ts,
                        TextMeasure {
                            text,
                            size,
                            line_height: my_tinh.line_h,
                            nowrap: my_tinh.nowrap,
                            letter_spacing: my_tinh.letter_spacing,
                            long_word_break: my_tinh.long_word_break,
                            line_clamp: my_tinh.line_clamp,
                            wrapped: Vec::new(),
                        },
                    )
                    .expect("taffy text leaf");
            }

            // padding：1~4 值 CSS 简写（与 Skia/Web 对齐）；负值无意义裁到 0。
            let zero = length(0.0);
            let mut pad_rect: taffy::geometry::Rect<taffy::style::LengthPercentage> = p("padding")
                .and_then(crate::style::parse_edges)
                .map(|e| Rect {
                    top: length(e[0].max(0.0)),
                    right: length(e[1].max(0.0)),
                    bottom: length(e[2].max(0.0)),
                    left: length(e[3].max(0.0)),
                })
                .unwrap_or(Rect {
                    top: zero,
                    right: zero,
                    bottom: zero,
                    left: zero,
                });
            // padding 逐边 + RN 水平/垂直简写（paddingHorizontal/paddingVertical）：
            // 级联顺序与 Skia/Web/margin 一致——padding 简写 → horizontal/vertical
            // → 逐边最高优先级。过去三端都忽略这些键，RN app 内边距失效。
            if let Some(v) = p("padding-horizontal").and_then(parse_px) {
                if v >= 0.0 {
                    let d = length(v);
                    pad_rect.right = d;
                    pad_rect.left = d;
                }
            }
            if let Some(v) = p("padding-vertical").and_then(parse_px) {
                if v >= 0.0 {
                    let d = length(v);
                    pad_rect.top = d;
                    pad_rect.bottom = d;
                }
            }
            for (key, edge) in [
                ("padding-top", 0),
                ("padding-right", 1),
                ("padding-bottom", 2),
                ("padding-left", 3),
            ] {
                if let Some(v) = p(key).and_then(parse_px) {
                    if v >= 0.0 {
                        let d = length(v);
                        match edge {
                            0 => pad_rect.top = d,
                            1 => pad_rect.right = d,
                            2 => pad_rect.bottom = d,
                            _ => pad_rect.left = d,
                        }
                    }
                }
            }
            // margin：1~4 值简写 + 四边单独覆盖（CSS 级联顺序），负值裁到 0。
            // taffy 的 margin 是 Rect<LengthPercentageAuto>，与 padding 类型不同。
            let auto_zero = taffy::style_helpers::length(0.0);
            let mut margin_rect: taffy::geometry::Rect<taffy::style::LengthPercentageAuto> =
                p("margin")
                    .and_then(crate::style::parse_edges)
                    .map(|e| Rect {
                        top: length(e[0].max(0.0)),
                        right: length(e[1].max(0.0)),
                        bottom: length(e[2].max(0.0)),
                        left: length(e[3].max(0.0)),
                    })
                    .unwrap_or(Rect {
                        top: auto_zero,
                        right: auto_zero,
                        bottom: auto_zero,
                        left: auto_zero,
                    });
            // RN marginHorizontal/marginVertical：简写之后、逐边之前覆盖（CSS 级联顺序）。
            // cavos-mobile 等 RN app 用它做 scrollView 横向内缩，过去三端静默忽略。
            if let Some(v) = p("margin-horizontal").and_then(parse_px) {
                let d = length(v.max(0.0));
                margin_rect.right = d;
                margin_rect.left = d;
            }
            if let Some(v) = p("margin-vertical").and_then(parse_px) {
                let d = length(v.max(0.0));
                margin_rect.top = d;
                margin_rect.bottom = d;
            }
            for (i, key) in ["margin-top", "margin-right", "margin-bottom", "margin-left"]
                .iter()
                .enumerate()
            {
                if let Some(v) = p(key).and_then(parse_px) {
                    let d = length(v.max(0.0));
                    match i {
                        0 => margin_rect.top = d,
                        1 => margin_rect.right = d,
                        2 => margin_rect.bottom = d,
                        _ => margin_rect.left = d,
                    }
                }
            }
            // gap：简写兜底双轴；row-gap/column-gap 分别覆盖纵向/横向（CSS 语义，
            // 修正旧实现拿 column-gap 顶替 gap 用的问题）。
            let gap_base = p("gap").and_then(parse_px);
            let col_gap = p("column-gap")
                .and_then(parse_px)
                .or(gap_base)
                .unwrap_or(0.0);
            let row_gap = p("row-gap").and_then(parse_px).or(gap_base).unwrap_or(0.0);
            // absolute：浮层/遮罩（gx-role）或显式 position:absolute 都脱离父 flex 流。
            // 浮层位置由第二遍按锚点矩形单独计算；通用 absolute 用 inset 由 Taffy 定位。
            let st = crate::style::parse_style(node);
            let is_abs = is_overlay(node) || st.position == crate::style::Position::Absolute;
            let mut style = Style {
                position: if is_abs {
                    Position::Absolute
                } else {
                    Position::Relative
                },
                flex_direction: dir_of(p("flex-direction").unwrap_or("column")),
                padding: pad_rect,
                margin: margin_rect,
                gap: Size {
                    width: length(col_gap),
                    height: length(row_gap),
                },
                align_items: align_of(p("align-items")),
                align_content: align_content_of(p("align-content")),
                flex_wrap: wrap_of(p("flex-wrap")),
                justify_content: justify_of(p("justify-content")),
                // overflow 容器的直接子项不压缩，保证内容可溢出 → 滚动可生效。
                // 非 flex 容器（Web 侧 block 布局）的子节点同样不压缩，保持显式 height。
                flex_shrink: if parent_scrollable || !parent_is_flex { 0.0 } else { 1.0 },
                ..Default::default()
            };
            // flex 简写（CSS / React Native Yoga 标准写法）：
            //   flex:1 == flex-grow:1 flex-shrink:1 flex-basis:0
            // Taffy 默认 flex_basis=auto（按内容宽度打底），等分容器必须设 0，
            // 否则 4 个按钮在 400px 行里挤成内容宽度（RN Calculator 布局 bug）。
            if let Some(raw) = p("flex") {
                let s = raw.trim();
                match s {
                    "none" => {
                        style.flex_grow = 0.0;
                        style.flex_shrink = 0.0;
                    }
                    "auto" => {
                        style.flex_grow = 1.0;
                        style.flex_shrink = 1.0;
                    }
                    _ => {
                        let parts: Vec<&str> = s.split_whitespace().collect();
                        if parts.len() == 1 {
                            if let Ok(n) = parts[0].parse::<f32>() {
                                style.flex_grow = n.max(0.0);
                                style.flex_shrink = 1.0;
                                style.flex_basis = Dimension::Length(0.0);
                            }
                        } else if parts.len() >= 2 {
                            if let (Ok(g), Ok(sh)) =
                                (parts[0].parse::<f32>(), parts[1].parse::<f32>())
                            {
                                style.flex_grow = g.max(0.0);
                                style.flex_shrink = sh.max(0.0);
                            }
                            if parts.len() >= 3 {
                                if let Some(b) = parse_px(parts[2]) {
                                    style.flex_basis = Dimension::Length(b);
                                }
                            }
                        }
                    }
                }
            }
            // 显式 flex-grow / flex-shrink / flex-basis 覆盖简写值。
            if let Some(v) = p("flex-grow").and_then(parse_px) {
                style.flex_grow = v.max(0.0);
            }
            if let Some(v) = p("flex-shrink").and_then(parse_px) {
                style.flex_shrink = v.max(0.0);
            }
            if let Some(v) = p("flex-basis").and_then(parse_px) {
                style.flex_basis = Dimension::Length(v);
            }
            // min/max 尺寸约束。
            if let Some(v) = p("min-width").and_then(parse_px) {
                style.min_size.width = length(v);
            }
            if let Some(v) = p("min-height").and_then(parse_px) {
                style.min_size.height = length(v);
            }
            if let Some(v) = p("max-width").and_then(parse_px) {
                style.max_size.width = length(v);
            }
            if let Some(v) = p("max-height").and_then(parse_px) {
                style.max_size.height = length(v);
            }
            // inset：top/right/bottom/left（NaN=auto 跳过）。与 Skia 语义一致。
            if is_abs {
                let i = st.inset;
                if !i[0].is_nan() {
                    style.inset.top = length(i[0]);
                }
                if !i[1].is_nan() {
                    style.inset.right = length(i[1]);
                }
                if !i[2].is_nan() {
                    style.inset.bottom = length(i[2]);
                }
                if !i[3].is_nan() {
                    style.inset.left = length(i[3]);
                }
            }
            // 显式宽高；根节点即使未声明也填满窗口。
            // 百分比宽度（RN 井字棋格子 width:"33.3%"）用 Taffy Dimension::Percent，
            // 值为 0..1；parse_px 不认 "%"，需单独解析。
            let parse_dim = |raw: Option<&str>| -> Option<Dimension> {
                let r = raw?;
                let t = r.trim();
                if let Some(pct) = t.strip_suffix('%') {
                    pct.trim().parse::<f32>().ok().map(|v| Dimension::Percent(v / 100.0))
                } else {
                    parse_px(t).map(Dimension::Length)
                }
            };
            let dim_w = parse_dim(p("width"));
            let dim_h = parse_dim(p("height"));
            if let Some(d) = dim_w {
                style.size.width = d;
            } else if is_root {
                style.size.width = length(avail_w);
            }
            if let Some(d) = dim_h {
                style.size.height = d;
            } else if is_root {
                style.size.height = length(avail_h);
            }

            // 摊平 Fragment：透明包装不引入布局节点，其 children 直接挂到当前父节点。
            let mut kids: Vec<&crate::scene::SceneNode> = Vec::new();
            fn flatten<'a>(
                n: &'a crate::scene::SceneNode,
                out: &mut Vec<&'a crate::scene::SceneNode>,
            ) {
                for c in &n.children {
                    if c.typ == NodeType::Fragment {
                        flatten(c, out);
                    } else {
                        out.push(c);
                    }
                }
            }
            flatten(node, &mut kids);
            let child_scrollable = st.overflow.clips_any();
            let child_is_flex = is_flex_container(node);
            let child_nodes: Vec<taffy::NodeId> = kids
                .iter()
                .map(|c| {
                    build(
                        taffy,
                        c,
                        false,
                        child_scrollable,
                        child_is_flex,
                        color,
                        size,
                        avail_w,
                        avail_h,
                        my_tinh,
                    )
                })
                .collect();

            taffy
                .new_with_children(style, &child_nodes)
                .expect("taffy container")
        }

        let hit = cache.sig == sig && cache.tree.is_some();
        if !hit {
            cache.rebuilds += 1;
            let mut fresh = TaffyTree::new();
            // 关闭 Taffy 布局值取整（默认开启）：取整会把 measure 出的分数宽度
            // （如 "LIVE"@10px = 22.4px）舍成 22，emit 端拿取整盒宽再折行，0.4px
            // 的舍入差导致英文单词被腰斩（实测踩坑："LIV\nE" / "operato\nr" /
            // "CLEA\nR"）。measure 与 wrap 必须同一口径，布局值保持浮点。
            fresh.disable_rounding();
            let root_node = build(
                &mut fresh,
                root,
                true,
                false,
                true,
                (0, 0, 0), // CSS 默认文字色为黑色；对齐 web，避免浅灰默认色导致文字冲淡
                16.0,
                avail_w,
                avail_h,
                TextInherit::default(),
            );
            fresh
                .compute_layout_with_measure(
                    root_node,
                    Size {
                        width: AvailableSpace::Definite(avail_w),
                        height: AvailableSpace::Definite(avail_h),
                    },
                    |known, avail, _id, mctx, _style| measure_text(known, avail, mctx),
                )
                .expect("taffy compute_layout");
            cache.tree = Some((fresh, root_node));
            cache.sig = sig;
        }
        let (tree, root_node) = cache.tree.as_ref().expect("layout cache populated");
        let ctx = BuildCtx { taffy: tree };

        // ---- emit 缓存签名预计算（仅布局命中帧启用） ----
        // rebuild 帧 Taffy NodeId 漂移且已走全量路径：签名表置空 → emit 查询
        // 自然 miss、帧末旧槽全淘汰，语义自动退化为"不缓存"。
        // 签名遍历与 emit 同构（flat_children + 相同坐标/裁剪/继承传播），
        // 归纳保证：签名相等 ⇔ emit 全部输入相等 ⇔ 输出指令段等价。
        //
        // 快速内容签名：单 hasher 顺序遍历全树，哈希影响绘制输入的全部字段
        // （typ/kind/id/text/props/events/结构），但排除 scroll-top/scroll-left——
        // 这两个是纯位移量（坐标本就不入 emit 签名，滚动靠段平移复用）。
        // 用它判定"场景内容未变"以跨帧复用签名表：纯滚动帧跳过 render_sig
        // 全树遍历（实测 131 集占 2.35ms/帧，是卡顿主因）；任何内容/props
        // 变化都会改变签名，触发重算，保证与逐帧计算语义一致。
        fn content_signature(node: &crate::scene::SceneNode) -> u64 {
            use std::hash::{Hash, Hasher};
            fn walk(n: &crate::scene::SceneNode, h: &mut std::collections::hash_map::DefaultHasher) {
                (n.typ as u8).hash(h);
                n.kind.hash(h);
                n.id.hash(h);
                n.text.hash(h);
                // props：顺序无关求和（与 render_sig 同口径），排除纯位移 scroll 键。
                let mut sum: u64 = 0;
                for (k, v) in n.props.iter() {
                    if k == "scroll-top" || k == "scroll-left" {
                        continue;
                    }
                    let mut ph = std::collections::hash_map::DefaultHasher::new();
                    k.hash(&mut ph);
                    v.hash(&mut ph);
                    sum = sum.wrapping_add(ph.finish());
                }
                sum.hash(h);
                for e in &n.events {
                    e.hash(h);
                }
                for c in &n.children {
                    walk(c, h);
                }
            }
            let mut h = std::collections::hash_map::DefaultHasher::new();
            walk(node, &mut h);
            h.finish()
        }
        let csig = if hit { content_signature(root) } else { 0 };
        let sig_reuse = hit
            && cache
                .emit_sig_cache
                .as_ref()
                .map(|c| c.content_sig == csig)
                .unwrap_or(false);
        let emit_sig_map = if sig_reuse {
            // 内容未变：复用上一帧签名表，跳过 render_sig 全树遍历。
            // 滚动容器（含 scroll-top/left）的签名必须强制失效——它们的内容底/clip
            // 随 scroll 变化，需要每帧全量 emit 重算，子树再靠段平移命中。
            let c = cache.emit_sig_cache.as_ref().unwrap();
            let mut sigs = c.sigs.clone();
            for &nid in &c.scroll_nodes {
                if let Some((s, _)) = sigs.get_mut(&nid) {
                    *s = s.wrapping_add(1); // 扰动签名 → 强制 miss → 全量 emit
                }
            }
            sigs
        } else if hit {
            let mut sigs: std::collections::HashMap<taffy::NodeId, (u64, bool)> =
                std::collections::HashMap::new();
            let mut scroll_nodes: std::collections::HashSet<taffy::NodeId> =
                std::collections::HashSet::new();
            // 递归闭包展开为局部 fn：需要 BuildCtx（嵌套类型）。
            fn render_sig(
                node: &crate::scene::SceneNode,
                tnode: taffy::NodeId,
                ctx: &BuildCtx,
                inh: u64,
                parent_clip: ClipRect,
                cb: ClipRect,
                ox: f32,
                oy: f32,
                sigs: &mut std::collections::HashMap<taffy::NodeId, (u64, bool)>,
                scroll_nodes: &mut std::collections::HashSet<taffy::NodeId>,
            ) -> (u64, bool) {
                use std::hash::Hasher;
                // 主树遍不进入浮层子树（emit 同口径 skip）——浮层子树不入签名表。
                if is_overlay(node) {
                    return (0, false);
                }
                let lay = ctx.taffy.layout(tnode).expect("taffy layout");
                // 热路径优化：无 overflow/scroll props 的节点（绝大多数）跳过
                // parse_style 的字符串解析——默认语义（Visible/0.0）与之一致。
                let needs_style = node.props.contains_key("overflow")
                    || node.props.contains_key("overflow-x")
                    || node.props.contains_key("overflow-y")
                    || node.props.contains_key("scroll-left")
                    || node.props.contains_key("scroll-top")
                    || node.props.contains_key("position");
                let (st, st_cl, st_sl) = if needs_style {
                    let st = crate::style::parse_style(node);
                    let cl = st.overflow;
                    let sl = (st.scroll_left, st.scroll_top);
                    (st, cl, sl)
                } else {
                    (
                        crate::style::Style::default(),
                        crate::style::Overflow::Visible,
                        (0.0, 0.0),
                    )
                };
                // 滚动容器签名含 scroll 值，且其 clip 内容底随 scroll 变化；
                // 跨帧复用时必须强制这类节点 miss，走全量 emit 重算。
                if node.props.contains_key("scroll-top") || node.props.contains_key("scroll-left") {
                    scroll_nodes.insert(tnode);
                }
                let x0 = ox + lay.location.x;
                let y0 = oy + lay.location.y;
                let w = lay.size.width;
                let h = lay.size.height;
                // 与 emit 同口径应用 sticky 吸附，否则签名不含 sticky 偏移、
                // 命中旧槽会画在未吸附位置（滚动时表头不跟随）。
                let (x, y) = sticky_adjust_cb(&st, parent_clip, cb, x0, y0, w, h);
                let my_clip =
                    if node.typ == NodeType::Div && st_cl.clips_any() {
                        clip_intersect(parent_clip, Some((x, y, w, h)))
                    } else {
                        parent_clip
                    };
                // 继承滚动哈希：本节点的继承语义键值滚入，传给孩子（不含裁剪——
                // 裁剪由每节点显式编码 clip_hash(parent_clip)，见下）。
                let inh_child = {
                    let mut hh = std::collections::hash_map::DefaultHasher::new();
                    inh.hash(&mut hh);
                    for k in EMIT_INHERIT_PROPS {
                        if let Some(v) = node.props.get(*k) {
                            k.hash(&mut hh);
                            v.hash(&mut hh);
                        }
                    }
                    hh.finish()
                };
                let mut has_video = node.kind.eq_ignore_ascii_case("video");
                let mut kids: Vec<&crate::scene::SceneNode> = Vec::new();
                flat_children(node, &mut kids);
                let child_ox = x - st_sl.0;
                let child_oy = y - st_sl.1;
                // 本节点作为直接父的内容盒：overflow 容器取滚动内容底（随
                // scrollTop 移动），其余节点用自身矩形。签名与 emit 同口径。
                let child_cb: ClipRect = if node.typ == NodeType::Div
                    && st_cl.clips_any()
                {
                    let mut content_bottom = 0.0f32;
                    for (i, _) in kids.iter().enumerate() {
                        let ct = ctx.taffy.child_at_index(tnode, i).expect("taffy child");
                        let lay = ctx.taffy.layout(ct).expect("taffy layout");
                        content_bottom = content_bottom.max(lay.location.y + lay.size.height);
                    }
                    Some((x, y, w, (content_bottom - st_sl.1).max(0.0)))
                } else {
                    Some((x, y, w, h))
                };
                // 孩子签名先算（组合需要），返回值聚合成孩子列表哈希。
                let mut kid_h = std::collections::hash_map::DefaultHasher::new();
                for (i, c) in kids.iter().enumerate() {
                    let ct = ctx.taffy.child_at_index(tnode, i).expect("taffy child");
                    let (cs, cv) = render_sig(
                        c, ct, ctx, inh_child, my_clip, child_cb, child_ox, child_oy, sigs,
                        scroll_nodes,
                    );
                    cs.hash(&mut kid_h);
                    has_video |= cv;
                }
                // 本节点签名：结构身份 + 全 props 值（保守：任何值变化都失效）+
                // events + Taffy 布局尺寸 + 继承链 + 收到的裁剪。
                // 注意：**绝对坐标 x/y 不进签名**。滚动/位移时子树内容不变、只是整体
                // 平移，若把坐标编进签名会导致整棵子树缓存全 miss、每帧全量 emit
                // （实测 131 集剧集区滚动时 emit 命中=0、from_scene 2.5~15ms 卡顿）。
                // 命中时由 append_cmds_shifted 按 (当前x,y)-(缓存base_x,base_y) 平移整段。
                // 裁剪矩形仍进签名（视口/滚动位置变化必须使缓存失效）；w/h 进签名
                // （尺寸变化影响 wrap/居中，必须重新 emit）。
                let mut hh = std::collections::hash_map::DefaultHasher::new();
                inh.hash(&mut hh);
                clip_hash(parent_clip).hash(&mut hh);
                (node.typ as u8).hash(&mut hh);
                node.kind.hash(&mut hh);
                node.id.hash(&mut hh);
                node.text.hash(&mut hh);
                // 全 props 值参与（保守：任何值变化都失效）。顺序无关求和组合，
                // 免去排序分配（HashMap 迭代序不定 → 逐对独立哈希后 wrapping_add）。
                let mut props_sum: u64 = 0;
                for (k, v) in node.props.iter() {
                    let mut ph = std::collections::hash_map::DefaultHasher::new();
                    k.hash(&mut ph);
                    v.hash(&mut ph);
                    props_sum = props_sum.wrapping_add(ph.finish());
                }
                props_sum.hash(&mut hh);
                for e in &node.events {
                    e.hash(&mut hh);
                }
                w.to_bits().hash(&mut hh);
                h.to_bits().hash(&mut hh);
                kid_h.finish().hash(&mut hh);
                let sig = hh.finish();
                sigs.insert(tnode, (sig, has_video));
                (sig, has_video)
            }
            let (sig, has_video) = render_sig(
                root, *root_node, &ctx, 0, None, None, 0.0, 0.0, &mut sigs, &mut scroll_nodes,
            );
            debug_assert!(sigs.contains_key(root_node) && sigs.len() >= 1);
            let _ = (sig, has_video);
            // 存槽供后续纯滚动帧复用（内容签名 csig 不含 scroll 位移）。
            cache.emit_sig_cache = Some(crate::layout::EmitSigCache {
                content_sig: csig,
                sigs: sigs.clone(),
                scroll_nodes,
            });
            sigs
        } else {
            // 布局重建帧：NodeId 漂移，签名表失效，清空缓存。
            cache.emit_sig_cache = None;
            std::collections::HashMap::new()
        };

        // ---- 浮层第二遍布局 ----
        // 预遍历收集锚点矩形与浮层信息（坐标累加方式与 build/emit 完全一致）。
        struct OverlayInfo<'a> {
            node: &'a crate::scene::SceneNode,
            tnode: taffy::NodeId,
            x: f32,
            y: f32,
            w: f32,
            h: f32, // 主布局里的初始矩形（浮层的 size 有效，location 待覆盖）
        }
        fn scan<'a>(
            node: &'a crate::scene::SceneNode,
            tnode: taffy::NodeId,
            ctx: &BuildCtx,
            ox: f32,
            oy: f32,
            anchors: &mut std::collections::HashMap<String, (f32, f32, f32, f32)>,
            overlays: &mut Vec<OverlayInfo<'a>>,
            boxes: &mut Vec<(f32, f32, f32, f32, u64)>,
            models: &mut Vec<(u64, crate::inspector_overlay::BoxModel)>,
        ) {
            let lay = ctx.taffy.layout(tnode).unwrap();
            let x = ox + lay.location.x;
            let y = oy + lay.location.y;
            let w = lay.size.width;
            let h = lay.size.height;
            boxes.push((x, y, w, h, node.nid));
            // 盒模型数据（供 inspector 分层色块）：padding/border 取 taffy
            // 解析后的绝对像素；margin taffy Layout 不带，从 props 解析声明值。
            let pad = lay.padding;
            let bd = lay.border;
            let margin = crate::style::parse_edges(
                node.props.get("margin").map(|s| s.as_str()).unwrap_or(""),
            ).unwrap_or([0.0; 4]);
            let margin = [
                node.props.get("margin-top").and_then(|s| crate::style::parse_px(s)).unwrap_or(margin[0]),
                node.props.get("margin-right").and_then(|s| crate::style::parse_px(s)).unwrap_or(margin[1]),
                node.props.get("margin-bottom").and_then(|s| crate::style::parse_px(s)).unwrap_or(margin[2]),
                node.props.get("margin-left").and_then(|s| crate::style::parse_px(s)).unwrap_or(margin[3]),
            ];
            models.push((node.nid, crate::inspector_overlay::BoxModel {
                padding: [pad.top, pad.right, pad.bottom, pad.left],
                border: [bd.top, bd.right, bd.bottom, bd.left],
                margin,
                is_border_box: true,
            }));
            if let Some(id) = node.props.get("gx-anchor-id") {
                anchors.insert(id.clone(), (x, y, w, h));
            }
            if is_overlay(node) {
                overlays.push(OverlayInfo {
                    node,
                    tnode,
                    x,
                    y,
                    w,
                    h,
                });
            }
            let mut kids: Vec<&crate::scene::SceneNode> = Vec::new();
            flat_children(node, &mut kids);
            for (i, c) in kids.iter().enumerate() {
                let child_tnode = ctx.taffy.child_at_index(tnode, i).unwrap();
                scan(c, child_tnode, ctx, x, y, anchors, overlays, boxes, models);
            }
        }
        let mut anchors = std::collections::HashMap::new();
        let mut overlays: Vec<OverlayInfo> = Vec::new();
        scan(
            root,
            *root_node,
            &ctx,
            0.0,
            0.0,
            &mut anchors,
            &mut overlays,
            &mut dl.node_boxes,
            &mut dl.node_box_models,
        );

        // 计算每个浮层的目标绝对左上角，按整数身份索引（emit 时套用）。
        // 注意：GRX3 帧的字符串 id 全为空串，必须用 nid 区分各浮层。
        let mut overrides: std::collections::HashMap<String, (f32, f32)> =
            std::collections::HashMap::new();
        for ov in &overlays {
            if is_scrim(ov.node) {
                overrides.insert(ov_key(ov.node), (0.0, 0.0)); // 遮罩铺满，尺寸在 emit 时按画布覆盖
                continue;
            }
            if is_modal(ov.node) {
                // 视口居中（无锚点），与 Skia 端一致。
                overrides.insert(
                    ov_key(ov.node),
                    place_centered(ov.w, ov.h, avail_w, avail_h),
                );
                continue;
            }
            if is_portal(ov.node) {
                // 传送门根锚定画布原点：emit 的 override 直接作为绝对坐标使用，
                // 子树用 position:absolute + left/top 相对画布定位（如 top=955）。
                // 旧实现写 (-ov.x, -ov.y) 是双重平移——子树坐标本就相对画布，
                // 再减根在主树里的偏移会把浮层推到画布外（top=955 被算到顶部）。
                overrides.insert(ov_key(ov.node), (0.0, 0.0));
                continue;
            }
            if !is_popover(ov.node) {
                continue;
            }
            let mut target = (ov.x, ov.y);
            if let Some(anchor_id) = ov.node.props.get("gx-anchor") {
                if let Some(&(ax, ay, aw, ah)) = anchors.get(anchor_id) {
                    let offset = ov
                        .node
                        .props
                        .get("gx-offset")
                        .and_then(|s| parse_px(s.as_str()))
                        .unwrap_or(6.0);
                    let placement = ov
                        .node
                        .props
                        .get("gx-placement")
                        .map(|s| s.as_str())
                        .unwrap_or("bottom-start");
                    target = place_overlay(
                        ax, ay, aw, ah, ov.w, ov.h, placement, offset, avail_w, avail_h,
                    );
                }
            }
            overrides.insert(ov_key(ov.node), target);
        }

        // 让观测面 node_boxes 反映浮层的最终定位位置（与 emit/绘制一致）。
        // scan 全树时浮层根记录的是布局流原始坐标，place_overlay 的目标位置是
        // scan 之后才算出的；不在此同步，probe 从 GPU 导出的浮层 rect 就停在
        // 文档流原点（表现为「浮层位置与点击位置不对应」的假象）。
        for b in dl.node_boxes.iter_mut() {
            let (_, _, _, _, nid) = *b;
            let key = format!("n{}", nid);
            if let Some(&(tx, ty)) = overrides.get(&key) {
                b.0 = tx;
                b.1 = ty;
            }
        }

        // ---- emit：主树（跳过浮层）→ 遮罩 → 浮层，保证绘制层级 ----
        // 返回子树在"未施加本容器 scroll 偏移前"的绝对内容底边 Y，
        // 供 overflow 容器计算内容高度（内容高度 = 子树底边 - 容器顶）。
        fn emit(
            node: &crate::scene::SceneNode,
            tnode: taffy::NodeId,
            ctx: &BuildCtx,
            dl: &mut DisplayList,
            inherited_color: (u8, u8, u8),
            inherited_size: f32,
            ox: f32,
            oy: f32,
            overrides: &std::collections::HashMap<String, (f32, f32)>,
            avail_w: f32,
            avail_h: f32,
            skip_overlays: bool,
            parent_clip: ClipRect,
            cb: ClipRect,
            inherited_gradient: Option<crate::text_effects::LinearGradient>,
            inherited_selection: Option<SelectionDraw>,
            inherited_family: Option<String>,
            tinh: TextInherit,
            emit_sigs: &std::collections::HashMap<taffy::NodeId, (u64, bool)>,
            ecache: &mut crate::layout::EmitCache,
            cull: bool,
        ) -> f32 {
            // 主树遍历时跳过浮层子树（它们由后续的遮罩/浮层遍单独绘制，保证层级）。
            if skip_overlays && is_overlay(node) {
                return oy;
            }
            // 先算本节点绝对坐标 (x,y)：缓存命中时要据此平移缓存段。
            // 提前计算不影响未命中路径（下面继续复用这些值）。
            let lay = ctx.taffy.layout(tnode).expect("taffy layout");
            let (rx, ry) = overrides
                .get(&ov_key(node))
                .copied()
                .unwrap_or((ox + lay.location.x, oy + lay.location.y));
            let mut w = lay.size.width;
            let mut h = lay.size.height;
            if is_scrim(node) {
                w = avail_w;
                h = avail_h; // 遮罩覆盖整个画布
            }
            let st = crate::style::parse_style(node);
            let (x, y) = sticky_adjust_cb(&st, parent_clip, cb, rx, ry, w, h);

            // ---- emit 缓存查询（仅主树遍；签名表在布局命中帧预计算）----
            // 签名相等 ⇒ 输出段内容等价（坐标不入签名，见 render_sig）。含 video
            // 的子树禁缓存：video 当前帧每帧变化，签名无法覆盖解码产物。
            if skip_overlays {
                if let Some(&(sig, false)) = emit_sigs.get(&tnode) {
                    if let Some(slot) = ecache.lookup(tnode, sig) {
                        let dx = x - slot.base_x;
                        let dy = y - slot.base_y;
                        if dx.abs() < 0.01 && dy.abs() < 0.01 {
                            append_cmds(dl, &slot.cmds);
                        } else {
                            append_cmds_shifted(dl, &slot.cmds, dx, dy);
                        }
                        return slot.bottom;
                    }
                }
            }
            // 缓存未命中：全量 emit。记录本子树在各通道的起始下标，
            // 递归结束后按区间快照存槽（子树 push 一定落在区间内）。
            let m0 = dl.shapes.len();
            let m1 = dl.texts.len();
            let m2 = dl.hitboxes.len();
            let m6 = dl.svg_hits.len();
            let m3 = dl.inputs.len();
            let m4 = dl.scrollbars.len();
            let m5 = dl.measured.len();
            let m7 = dl.commands.len();
            let p = |k: &str| node.props.get(k).map(|s| s.as_str());
            let color = p("color").map(parse_color).unwrap_or(inherited_color);
            let size = p("font-size").and_then(parse_px).unwrap_or(inherited_size);
            // 统一 TextEffects：当前节点声明 gradient-text / background-clip:text + bg 渐变时，
            // 解析出渐变并传给文本子节点；否则沿用祖先渐变。语义与 Go text/effects.Parse 一致。
            let my_gradient = match crate::text_effects::TextEffects::from_props(&node.props).fill {
                crate::text_effects::TextFill::Gradient(g) => Some(g),
                _ => inherited_gradient,
            };
            // selection 与渐变同理：父 span 声明的 selection-range 继承给文本子节点，
            // 子节点自身声明则覆盖（Editor 代码行 span 声明区间，文本子节点消费）。
            let my_selection = parse_selection(&node.props).or(inherited_selection);
            // font-family 与渐变同理：父 span 声明的字体族继承给文本子节点。
            let my_family = parse_font_family(&node.props).or(inherited_family);
            // 文本继承链（字重/对齐/行高/空白折叠），与 build 的测量口径一致。
            let my_tinh = TextInherit::derive(&node.props, size, tinh);
            // 坐标 (x,y)、尺寸 (w,h)、st 已在缓存查询前算好，此处直接复用。

            // 回流实测尺寸：按稳定 node.id 上报最终布局宽高。虚拟列表等组件
            // 按 item 根节点 ID 订阅，据此修正 offsets 与锚定（对齐 virtua）。
            if !node.id.is_empty() || node.nid != 0 {
                dl.measured.push((node.nid, w, h));
            }

            // overflow 容器：本节点矩形成为子树的新裁剪边界；子树坐标减 scroll 偏移。
            let my_clip = child_clip_of(node, parent_clip, x, y, w, h);
            let child_ox = x - st.scroll_left;
            let child_oy = y - st.scroll_top;

            if node.typ == NodeType::Text {
                // y 是 Taffy 算出的文本行盒顶部；glyphon 会用 Buffer 的 Metrics
                // (font_size, line_height) 自行处理行盒内基线，故这里不加
                // 任何 size 比例的魔法偏移——否则紧凑容器（如 Input 高 20px）里文字会偏下。
                let line_h = if my_tinh.line_h > 0.0 {
                    my_tinh.line_h
                } else {
                    size * 1.35
                };
                // white-space:normal/nowrap/pre-line 与测量端同口径折叠空白。
                let folded = if my_tinh.preserve_nl {
                    crate::style::collapse_whitespace_keep_newlines(&node.text)
                } else if my_tinh.collapse_ws {
                    crate::style::collapse_whitespace(&node.text)
                } else {
                    node.text.clone()
                };
                // Issue 2 根治：折行口径必须与 measure 端完全一致。绘制端旧实现
                // 拿文本自身布局盒宽 w 重新折行，而 measure 用的是 Taffy 传入的
                // avail.width（收缩后的内容宽）——两端一旦不等（实测差 0.88px），
                // 测量说 1 行、绘制折 2 行，第二行落在分配的高度之外被裁剪，
                // 整段文字静默消失。改为直接复用 measure_text 在 compute_layout
                // 期间算好并缓存进 TextMeasure context 的折行结果（按 avail.width），
                // 两端同源、永不漂移。context 为空（known 尺寸 early-return 的
                // 罕见路径）时兜底按盒宽重折。
                // 注意：selection-range 是原文 rune 索引，折行插入 \n 会使其偏移。
                // 编辑器等宽行用 white-space:pre（nowrap=true）本就不折行，是主路径；
                // 折行文本上的 selection 索引偏移属已知边界，与测量端保持一致优先。
                let measured = ctx
                    .taffy
                    .get_node_context(tnode)
                    .map(|mc| (mc.wrapped.as_slice(), mc.nowrap));
                let mut lines = crate::wrap::resolve_wrap_lines(
                    measured,
                    &folded,
                    size,
                    w,
                    my_tinh.nowrap,
                    my_tinh.long_word_break,
                );
                // line-clamp：限制行数，末行省略号（measure 缓存可能已处理，幂等）。
                crate::util::clamp_lines_with_ellipsis(
                    &mut lines,
                    my_tinh.line_clamp,
                    size,
                    w,
                    my_tinh.letter_spacing,
                );
                let multiline = lines.len() > 1;
                // text-overflow:ellipsis：单行溢出时截断+省略号（对齐 Web）。
                // 只作用于单行；需在算 tw 前改写 lines，使居中定位与新文本一致。
                if my_tinh.ellipsis && !multiline && w > 0.0 {
                    if let Some(line) = lines.first_mut() {
                        *line = crate::util::apply_ellipsis(
                            line,
                            size,
                            w,
                            my_tinh.letter_spacing,
                        );
                    }
                }
                let text = lines.join("\n");
                // text-align 居中/右对齐的 text 宽度：取最长行的真实 advance
                // （与绘制字形同源，默认族对齐 Web 标准字体）+ (行内字符数-1)×
                // letter-spacing（CSS/cosmic：最后一字后不加间距）。
                // 这里必须用真实宽度而非 measure 的 0.56em 估算——否则字形墨迹
                // 会相对行盒偏移数像素（如 center 的 "abcd" 旧估算偏左 ~3px）。
                // 仅用于 align_offset，不参与折行（折行仍用 wrap::text_width 估算）。
                let tw = lines
                    .iter()
                    .map(|l| {
                        let mut lw = crate::wrap::text_width_real(l, size);
                        let n = l.chars().count() as f32;
                        if n > 1.0 {
                            lw += (n - 1.0) * my_tinh.letter_spacing;
                        }
                        lw
                    })
                    .fold(0.0f32, f32::max);
                // text-align：单行沿用 x 平移；多行由 glyphon 逐行 set_align（真实字形宽度）。
                let dx = if multiline {
                    0.0
                } else {
                    crate::style::align_offset(my_tinh.align, w, tw)
                };
                let block_h = line_h * lines.len() as f32;
                // cull=false（滚动容器子树）：不做 emit 期剔除，图元完整入段缓存，
                // 靠 GPU 绘制端 clip 裁剪。否则可见文本子集随 scroll 变化，而 chip
                // 签名不含 scroll → 跨 scroll 命中旧段 → 内容错位/空白（实测滚到底
                // 反向滚剧集网格全空）。
                if !cull || !clip_rejects(my_clip, x, y, size * 4.0, block_h.max(size * 1.35)) {
                    // 统一渐变文字：按 ch 边界把文本切成着色分段，glyphon 逐 span 上色。
                    // 折行后基于新文本生成 spans，保证分段与 buffer 字符一一对应。
                    let mut spans = my_gradient
                        .as_ref()
                        .map(|g| crate::text_effects::gradient_spans(&text, g, color))
                        .unwrap_or_default();
                    // 三端统一 selection：用本节点或父 span 继承的 selection 协议，
                    // 选中区间前景覆盖 base 分段。
                    // 注意：selection-range 是 rune 索引，折行插入 \n 会改变索引；
                    // 有 selection 时退化为不折行（编辑器等宽行不走折行路径）。
                    let selection = my_selection.clone();
                    if let Some(sel) = &selection {
                        if let Some(fg) = sel.color {
                            spans = crate::text_effects::selection_spans(
                                &text, &spans, color, sel.start, sel.end, fg,
                            );
                        }
                    }
                    dl.texts.push(TextDraw {
                        id: node.nid,
                        text,
                        x: x + dx,
                        y,
                        size,
                        color,
                        clip: my_clip,
                        spans,
                        selection,
                        family: my_family.clone(),
                        alpha: st.opacity,
                        weight: my_tinh.weight,
                        line_height: my_tinh.line_h,
                        align: my_tinh.align,
                        multiline,
                        strikethrough: my_tinh.strikethrough,
                        underline: my_tinh.underline,
                        letter_spacing: my_tinh.letter_spacing,
                                });
                    dl.commands.push(PaintCommand::Text(dl.texts.len() - 1));
                    // 行盒顶部 + 字号 ≈ 基线（与 glyphon Metrics 口径近似）。
                    let baseline_y = y + size;
                    // text-decoration:line-through：叠加一条删除线矩形，复用 quad 绘制。
                    if my_tinh.strikethrough && tw > 0.0 {
                        dl.shapes.push(strikethrough_shape(
                            x + dx,
                            baseline_y,
                            tw,
                            size,
                            color,
                            st.opacity,
                            my_clip,
                        ));
                        dl.commands.push(PaintCommand::Quad(dl.shapes.len() - 1));
                    }
                    // text-decoration:underline：叠加下划线矩形（基线下方）。
                    if my_tinh.underline && tw > 0.0 {
                        dl.shapes.push(underline_shape(
                            x + dx,
                            baseline_y,
                            tw,
                            size,
                            color,
                            st.opacity,
                            my_clip,
                        ));
                        dl.commands.push(PaintCommand::Quad(dl.shapes.len() - 1));
                    }
                }
                return y + block_h;
            }

            if node.typ == NodeType::Div {
                let bg_raw = p("bg").or_else(|| p("background"));
                // 8 位 hex（如 #00000099 遮罩）携带 alpha，必须保留并乘进
                // shape alpha；旧实现用 parse_color 丢掉 alpha，导致 Modal
                // scrim 变成完全不透明的纯黑、盖住整页背景。
                let bg_rgba = bg_raw.and_then(crate::style::parse_color_rgba);
                let bg = bg_rgba.map(|(r, g, b, _)| (r, g, b));
                let bg_alpha = bg_rgba.map(|(_, _, _, a)| a as f32 / 255.0).unwrap_or(1.0);
                // 通用渐变背景：带 gradient-text 标记的节点渐变只作用于文字，
                // 不画背景（与 Go paint.go 的例外一致）；其余节点的 bg 渐变画到容器。
                let is_gradient_text = node
                    .props
                    .get("gradient-text")
                    .map(|v| v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"))
                    .unwrap_or(false)
                    || node
                        .props
                        .get("background-clip")
                        .or_else(|| node.props.get("-webkit-background-clip"))
                        .map(|v| v.to_ascii_lowercase().contains("text"))
                        .unwrap_or(false);
                let bg_gradient = if is_gradient_text {
                    None
                } else {
                    bg_raw.and_then(crate::text_effects::parse_linear_gradient)
                };
                // border-radius：数值/px 为绝对值；"50%" 按盒子短边换算（CSS 圆形头像，
                // 与 Skia resolveRadius 同口径）。parse_px 不认 %，需单独解析。
                let radius = p("border-radius")
                    .and_then(|v| {
                        crate::style::parse_percent(v)
                            .map(|pct| w.min(h).max(0.0) * pct / 100.0)
                            .or_else(|| parse_px(v))
                    })
                    .unwrap_or(0.0);
                // 四角独立圆角 [TL,TR,BR,BL]：逐角 prop 缺省时沿用统一 radius。
                // 绘制端当前用 max(四角) 统一半径近似（gx_gpu SDF 只吃单 r）；
                // 字段保留供协议一致与 threeway/单测断言，Web/Skia 为原生逐角。
                let corner_keys = [
                    "border-top-left-radius", "border-top-right-radius",
                    "border-bottom-right-radius", "border-bottom-left-radius",
                ];
                let mut corner_vals = [radius; 4];
                let mut has_corner = false;
                for (i, k) in corner_keys.iter().enumerate() {
                    if let Some(v) = p(k).and_then(parse_px) {
                        corner_vals[i] = v;
                        has_corner = true;
                    }
                }
                let corners = if has_corner { Some(corner_vals) } else { None };
                // corner-style=continuous：Apple 连续圆角（superellipse），默认 quarter circle。
                let continuous = p("corner-style")
                    .map(|v| v.trim().eq_ignore_ascii_case("continuous"))
                    .unwrap_or(false);
                let border = p("border").map(|c| {
                    let bw = p("border-width").and_then(parse_px).unwrap_or(1.0);
                    // 与背景色同理：border 可能是半透明高光 token（#ffffff14 = 8% 白），
                    // 必须用 parse_color_rgba 保留 alpha；旧实现用 parse_color 丢掉
                    // alpha 再在 render 里硬编码 255，把发丝高光画成纯白实线。
                    let rgba = crate::style::parse_color_rgba(c).unwrap_or((255, 255, 255, 255));
                    (rgba, bw)
                });
                // 单边边框（RN borderBottomWidth:0.5 + borderColor）：
                // border-color / border 为四边默认色，border-width 为默认宽，单边属性覆盖。
                // 与 Skia 同口径；有单边声明时统一 border 让位（互斥）。
                let def_color = p("border-color")
                    .and_then(crate::style::parse_color_rgba)
                    .or_else(|| border.map(|b| b.0))
                    .unwrap_or((0, 0, 0, 255));
                let def_width = p("border-width").and_then(parse_px).unwrap_or(0.0);
                let mut edges: [((u8, u8, u8, u8), f32); 4] =
                    [(def_color, def_width), (def_color, def_width), (def_color, def_width), (def_color, def_width)];
                let mut has_edge = false;
                for (i, k) in ["border-top-width", "border-right-width", "border-bottom-width", "border-left-width"].iter().enumerate() {
                    if let Some(v) = p(k).and_then(parse_px) {
                        edges[i].1 = v;
                        has_edge = true;
                    }
                }
                for (i, k) in ["border-top-color", "border-right-color", "border-bottom-color", "border-left-color"].iter().enumerate() {
                    if let Some(c) = p(k).and_then(crate::style::parse_color_rgba) {
                        edges[i].0 = c;
                        has_edge = true;
                    }
                }
                let edges = if has_edge { Some(edges) } else { None };
                let border = if has_edge { None } else { border };
                if !clip_rejects(my_clip, x, y, w, h) {
                    // img 原语：<img src> 走原生解码（data URI / 本地路径），与 Go 端
                    // runtime/imgutil 的 src 语义一致。解码按 src 缓存（image.rs）。
                    let img_src = p("src").unwrap_or("");
                    let img_fit = ObjectFit::parse(p("object-fit"));
                    let img = if node.kind.eq_ignore_ascii_case("img") {
                        crate::image::load(img_src).map(|pix| (std::sync::Arc::new(pix), img_fit))
                    } else {
                        None
                    };
                    // SVG 精确拾取：img 节点 src 为 SVG 且带交互事件时，登记 ID 图拾取区。
                    // 视觉图与 ID 图共用 src+dpr=1，坐标经 fit_rect 逆映射，天然一致。
                    if node.kind.eq_ignore_ascii_case("img")
                        && !img_src.is_empty()
                        && crate::svg_pick::is_svg_src(img_src)
                        && node.events.iter().any(|e| e.starts_with("on"))
                    {
                        if let Some(pick) = crate::svg_pick::pick_map(img_src, 1.0) {
                            dl.svg_hits.push(SvgHitRegion {
                                nid: node.nid,
                                x,
                                y,
                                w,
                                h,
                                fit: img_fit,
                                pick,
                            });
                        }
                    }
                    // CSS 背景图：background-image 的 src 解码按 src 缓存（image.rs），
                    // 与 <img> 共用解码器；size/position/repeat 已在 st.bg_image 解析。
                    let bg_image = if st.bg_image.src.is_empty() {
                        None
                    } else {
                        crate::image::load(&st.bg_image.src).map(|pix| {
                            (
                                std::sync::Arc::new(pix),
                                st.bg_image.size,
                                st.bg_image.pos,
                                st.bg_image.repeat,
                            )
                        })
                    };
                    // canvas 原语：v2 位图命令流优先，v1 Op 列表兜底。
                    // 两者都在 Props 里（core 双写），后端只走一条路径避免重复绘制。
                    let is_canvas = node.kind.eq_ignore_ascii_case("canvas");
                    let canvas_cmds = if is_canvas {
                        let cmds = crate::canvas_bitmap::decode(p("canvas-cmds").unwrap_or(""));
                        if cmds.is_empty() { None } else { Some(std::sync::Arc::new(cmds)) }
                    } else {
                        None
                    };
                    // v1 仍保留解析：v2 执行失败时 render 阶段可回退；无 v2 时直接用。
                    let canvas = if is_canvas {
                        let ops = crate::canvas::decode(p("canvas-ops").unwrap_or(""));
                        if ops.is_empty() {
                            None
                        } else {
                            Some(std::sync::Arc::new(ops))
                        }
                    } else {
                        None
                    };
                    // canvas 节点 ID：位图缓冲按此索引（持久纹理的 key）。
                    let canvas_id = if is_canvas { node_id_str(node) } else { String::new() };
                    // video 原语：ffmpeg 子进程解码动画（video.rs），当前帧在此取。
                    let is_video = node.kind.eq_ignore_ascii_case("video");
                    let video_frame = if is_video {
                        crate::video::frame(&node_id_str(node)).map(std::sync::Arc::new)
                    } else {
                        None
                    };
                    dl.shapes.push(ShapeDraw {
                        x,
                        y,
                        w,
                        h,
                        bg: bg.unwrap_or((0, 0, 0)),
                        // 有渐变时纯色底不绘制，由 LinearGradient shader 填充（对齐 Skia/canvas 端）。
                        bg_present: bg.is_some() && bg_gradient.is_none(),
                        bg_gradient,
                        radius,
                        continuous,
                        corners,
                        border,
                        edges,
                        shadow: st.shadow.clone(),
                        clip: my_clip,
                        img,
                        bg_image,
                        canvas,
                        canvas_cmds,
                        canvas_id,
                        alpha: st.opacity * bg_alpha,
                        video: video_frame,
                        video_id: if is_video {
                            node_id_str(node)
                        } else {
                            String::new()
                        },
                        rotate: st.transform.rotate,
                        translate_x: st.transform.translate_x,
                        translate_y: st.transform.translate_y,
                        scale: st.transform.scale,
                        scale_x: st.transform.scale_x,
                        scale_y: st.transform.scale_y,
                    });
                    dl.commands.push(PaintCommand::Quad(dl.shapes.len() - 1));
                }
                // pointer-events:none：节点自身不作为鼠标目标（仍绘制，后代照常
                // 命中——CSS 命中语义）；cursor 随命中框透出供宿主切换系统光标。
                let pe_none = node
                    .props
                    .get("pointer-events")
                    .map(|s| s.trim().eq_ignore_ascii_case("none"))
                    .unwrap_or(false);
                if let Some(ev) = node.events.iter().find(|e| e.starts_with("on")) {
                    if !pe_none {
                        // 命中优先级标志：用「是否浮层遍」而非节点自身 gx-role。
                        // 浮层遍（scrim / popover / modal / portal 及其整棵子树）写的 hitbox
                        // 都算高优先级，才能在 display.hit 里压过主树；浮层内部再按面积最小
                        // 决胜——菜单项 select-option 面积远小于全屏 scrim，故点菜单项命中
                        // 选项而非 scrim（旧逻辑只认 overlay 角色，scrim 全屏且优先级最高，
                        // 导致菜单项永远被 scrim 抢走，点击只关菜单不选值）。
                        dl.hitboxes.push((
                            x,
                            y,
                            w,
                            h,
                            node.nid,
                            ev.clone(),
                            !skip_overlays,
                            my_clip,
                            node.props.get("cursor").cloned().unwrap_or_default(),
                        ));
                    }
                }
                if node.props.contains_key("gx-input-id") && !pe_none {
                    dl.inputs.push((x, y, w, h, node.nid));
                }
            }

            let mut kids: Vec<&crate::scene::SceneNode> = Vec::new();
            flat_children(node, &mut kids);
            let mut subtree_bottom = y + h; // 至少到自身底边
                                            // z-index：按值稳定排序绘制/命中顺序（负值垫底、正值置顶，同值保持
                                            // 文档序）。Taffy 子节点顺序不变，按原始下标取 child_tnode。
            let ordered: Vec<(usize, &crate::scene::SceneNode)> = {
                let mut v: Vec<(usize, &crate::scene::SceneNode)> =
                    kids.iter().enumerate().map(|(i, c)| (i, *c)).collect();
                v.sort_by_key(|&(_, c)| crate::style::parse_style(c).z_index);
                v
            };
            // 本节点作为直接父的内容盒：overflow 容器取滚动内容底（随 scrollTop
            // 移动），其余节点用自身矩形。与 render_sig 的 child_cb 同口径。
            let child_cb: ClipRect = if node.typ == NodeType::Div
                && st.overflow.clips_any()
            {
                let mut content_bottom = 0.0f32;
                for (i, _) in kids.iter().enumerate() {
                    let ct = ctx.taffy.child_at_index(tnode, i).expect("taffy child");
                    let lay = ctx.taffy.layout(ct).expect("taffy layout");
                    content_bottom = content_bottom.max(lay.location.y + lay.size.height);
                }
                Some((x, y, w, (content_bottom - st.scroll_top).max(0.0)))
            } else {
                Some((x, y, w, h))
            };
            for &(orig_i, c) in ordered.iter() {
                let child_tnode = ctx
                    .taffy
                    .child_at_index(tnode, orig_i)
                    .expect("taffy child");
                let child_bottom = emit(
                    c,
                    child_tnode,
                    ctx,
                    dl,
                    color,
                    size,
                    child_ox,
                    child_oy,
                    overrides,
                    avail_w,
                    avail_h,
                    skip_overlays,
                    my_clip,
                    child_cb,
                    my_gradient.clone(),
                    my_selection.clone(),
                    my_family.clone(),
                    my_tinh,
                    emit_sigs,
                    &mut *ecache,
                    // 进入 overflow 裁剪容器后，子树图元需完整入缓存段（不随 scroll
                    // 变化被剔除），否则跨 scroll 命中旧段导致内容错位/空白。
                    cull && !(node.typ == NodeType::Div && st.overflow.clips_any()),
                );
                if child_bottom > subtree_bottom {
                    subtree_bottom = child_bottom;
                }
            }

            // overflow 容器：内容未滚动底边 = 子树底边 + scrollTop（还原子树被减去的偏移）。
            // 内容高度 = 未滚动底边 - 容器顶。溢出则生成滚动条几何（alpha 由 render 驱动）。
            // 必须用 shows_scrollbar()（只 auto/scroll）：hidden 虽是滚动容器（脚本可滚），
            // 但 CSS 规定其不显示滚动条；用 scrollable() 会让 hidden 内容超高时画出
            // 一根「滚轮滚不动」的死滚动条（实测 vidpeek 右栏双滚动条）。
            if node.typ == NodeType::Div && st.overflow.shows_scrollbar() {
                let content_h = (subtree_bottom + st.scroll_top - y).max(h);
                if let Some(sb) = scrollbar_geometry(x, y, w, h, content_h, st.scroll_top, 0.0) {
                    dl.scrollbars.push(sb);
                }
            }

            // 返回给父的"未施加本节点 scroll 前"的内容底边：
            // 本节点子树坐标是 child_oy = y - scroll_top，加回 scroll_top 得到父坐标系下的位置。
            let bottom =
                if node.typ == NodeType::Div && st.overflow.clips_any() {
                    subtree_bottom + st.scroll_top
                } else {
                    subtree_bottom
                };
            // emit 缓存存槽（仅主树遍；按区间快照本子树产出的指令段）。
            if skip_overlays {
                if let Some(&(sig, false)) = emit_sigs.get(&tnode) {
                    ecache.store(
                        tnode,
                        sig,
                        NodeCmds {
                            shapes: dl.shapes[m0..].to_vec(),
                            texts: dl.texts[m1..].to_vec(),
                            // 全局索引 → 相对本段起点的索引，供 append_cmds 平移重放。
                            commands: dl.commands[m7..]
                                .iter()
                                .map(|c| match *c {
                                    PaintCommand::Quad(i) => PaintCommand::Quad(i - m0),
                                    PaintCommand::Text(i) => PaintCommand::Text(i - m1),
                                    PaintCommand::LayerEnd => PaintCommand::LayerEnd,
                                })
                                .collect(),
                            hitboxes: dl.hitboxes[m2..].to_vec(),
                            svg_hits: dl.svg_hits[m6..].to_vec(),
                            inputs: dl.inputs[m3..].to_vec(),
                            scrollbars: dl.scrollbars[m4..].to_vec(),
                            measured: dl.measured[m5..].to_vec(),
                        },
                        bottom,
                        x,
                        y,
                    );
                }
            }
            bottom
        }

        // 帧开始：清空指令缓存 live 集（帧末 retain 淘汰滚出视口的子树）。
        cache.emit.begin_frame();
        // 绘制分层：emit 三遍（主树 / scrim / 浮层内容）各自结束后记录 shape/text
        // 累计边界。绘制端按层交替画 shapes→texts：上层面板 quad 画在下层文字
        // 之后，天然遮挡。替代旧实现「glyphon 统一画所有文字 → 事后按浮层矩形
        // 给下层文字打透明掩码」的补丁方案（无法处理半字遮挡、fixed 浮层滚动、
        // 圆角边缘等边界，且 paint 层估算字宽与真实字形度量不一致会漏判）。
        dl.shape_layer_ends.clear();
        dl.text_layer_ends.clear();
        // 第一遍：主树，跳过浮层子树。
        emit(
            root,
            *root_node,
            &ctx,
            &mut dl,
            (0, 0, 0), // CSS 默认文字色为黑色；对齐 web，避免浅灰默认色导致文字冲淡
            16.0,
            0.0,
            0.0,
            &overrides,
            avail_w,
            avail_h,
            true,
            None,
            None,
            None,
            None,
            None,
            TextInherit::default(),
            &emit_sig_map,
            &mut cache.emit,
            true,
        );
        // 层 0 结束：主树（无浮层时的完整画面）。
        dl.shape_layer_ends.push(dl.shapes.len());
        dl.text_layer_ends.push(dl.texts.len());
        dl.commands.push(PaintCommand::LayerEnd);
        // 第二遍：遮罩（拦截外部点击）。
        for ov in overlays.iter().filter(|o| is_scrim(o.node)) {
            emit(
                ov.node,
                ov.tnode,
                &ctx,
                &mut dl,
                (0, 0, 0), // CSS 默认文字色为黑色；对齐 web，避免浅灰默认色导致文字冲淡
                16.0,
                0.0,
                0.0,
                &overrides,
                avail_w,
                avail_h,
                false,
                None,
                None,
                None,
                None,
                None,
                TextInherit::default(),
                &emit_sig_map,
                &mut cache.emit,
                true,
            );
        }
        // 层 1 结束：scrim（全屏遮罩，拦截外部点击）。
        dl.shape_layer_ends.push(dl.shapes.len());
        dl.text_layer_ends.push(dl.texts.len());
        dl.commands.push(PaintCommand::LayerEnd);
        // 第三遍：内容浮层 popover → modal → portal（最上层），按角色分层保证层级稳定。
        for role in ["popover", "modal", "portal"] {
            for ov in overlays.iter().filter(|o| gx_role(o.node) == role) {
                emit(
                    ov.node,
                    ov.tnode,
                    &ctx,
                    &mut dl,
                    (0, 0, 0), // CSS 默认文字色为黑色；对齐 web，避免浅灰默认色导致文字冲淡
                    16.0,
                    0.0,
                    0.0,
                    &overrides,
                    avail_w,
                    avail_h,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                    TextInherit::default(),
                    &emit_sig_map,
                    &mut cache.emit,
                    true,
                );
            }
        }
        // 层 2 结束：内容浮层（popover/modal/portal）。浮层面板的 quad 在本层
        // shapes 里、浮层文字在本层 texts 里，绘制端按层交替绘制即天然实现
        // 「浮层盖住下层文字、浮层文字盖住面板」，无需事后掩码补丁。
        dl.shape_layer_ends.push(dl.shapes.len());
        dl.text_layer_ends.push(dl.texts.len());
        dl.commands.push(PaintCommand::LayerEnd);
        // 帧结束：淘汰本帧未出现的槽（滚出视口 / 删除的子树）。
        cache.emit.end_frame();
        dl
    }

    /// 命中测试：浮层/遮罩优先于普通内容；同级内面积最小的包含点命中。
    /// 第 9 元素是 cursor 形状（宿主据此切换系统光标）。
    pub(crate) fn hit(
        &self,
        x: f32,
        y: f32,
    ) -> Option<&(f32, f32, f32, f32, u64, String, bool, ClipRect, String)> {
        type Hit<'a> = &'a (f32, f32, f32, f32, u64, String, bool, ClipRect, String);
        fn min_area<'a, I: Iterator<Item = Hit<'a>>>(items: I) -> Option<Hit<'a>> {
            items.min_by(|a, b| {
                (a.2 * a.3)
                    .partial_cmp(&(b.2 * b.3))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        }
        let contains = |h: &Hit<'_>| {
            if !(x >= h.0 && x <= h.0 + h.2 && y >= h.1 && y <= h.1 + h.3) {
                return false;
            }
            // 祖先 overflow 裁剪：点必须落在裁剪矩形内。
            match h.7 {
                None => true,
                Some((cx, cy, cw, ch)) => x >= cx && x <= cx + cw && y >= cy && y <= cy + ch,
            }
        };
        // 浮层优先（popover 内容不该被底层小按钮抢走命中）。
        min_area(self.hitboxes.iter().filter(|h| h.6 && contains(h)))
            .or_else(|| min_area(self.hitboxes.iter().filter(|h| !h.6 && contains(h))))
    }

    /// SVG 精确拾取：给定点击逻辑坐标，返回 (node_id, 命中图元 id, data-path-id)。
    /// 仅当点落在某个登记了 ID 图的 SVG img 节点内、且该点像素非背景时命中。
    /// 用 object-fit 逆映射把逻辑坐标换算回 ID 图像素坐标，与视觉图共用 fit_rect 口径。
    pub(crate) fn hit_svg(&self, x: f32, y: f32) -> Option<(u64, u32, String)> {
        for region in &self.svg_hits {
            // 先做矩形粗筛（含 object-fit 实际绘制区）。
            let (dst, _uv) = fit_rect(
                region.pick.width as f32,
                region.pick.height as f32,
                region.fit,
                region.x,
                region.y,
                region.w,
                region.h,
            );
            if dst[2] <= 0.0 || dst[3] <= 0.0 {
                continue;
            }
            if x < dst[0] || x > dst[0] + dst[2] || y < dst[1] || y > dst[1] + dst[3] {
                continue;
            }
            // 逻辑坐标 -> ID 图像素（fit_rect 的 uv=[0,0,iw,ih]，线性逆映射）。
            let px = (((x - dst[0]) / dst[2]) * region.pick.width as f32)
                .floor()
                .clamp(0.0, region.pick.width.saturating_sub(1) as f32) as u32;
            let py = (((y - dst[1]) / dst[3]) * region.pick.height as f32)
                .floor()
                .clamp(0.0, region.pick.height.saturating_sub(1) as f32) as u32;
            if let Some((elem_id, label)) = region.pick.pick_pixel(px, py) {
                return Some((region.nid, elem_id, label));
            }
        }
        None
    }
}

// ---------- Renderer ----------

#[cfg(test)]
mod scrollbar_tests {
    use super::*;

    #[test]
    pub(crate) fn no_scrollbar_when_content_fits() {
        // 内容高度 <= 容器高度：不显示滚动条。
        assert!(scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 180.0, 0.0, 1.0).is_none());
        assert!(scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 200.0, 0.0, 1.0).is_none());
    }

    #[test]
    pub(crate) fn scrollbar_thumb_geometry() {
        // 容器 100×200，内容高 600 → maxScroll=400。
        // thumb_h = 200*200/600 = 66.67（> 最小 32）。
        // scrollTop=0 → thumb 在顶；scrollTop=400 → thumb 在底。
        let top = scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 600.0, 0.0, 1.0).unwrap();
        assert!((top.thumb_h - 66.67).abs() < 1.0, "thumb_h={}", top.thumb_h);
        assert!(
            (top.thumb_y - 0.0).abs() < 0.01,
            "thumb_y at top={}",
            top.thumb_y
        );
        assert!((top.y - 0.0).abs() < 0.01);
        assert!(
            (top.x - (100.0 - SB_TRACK_W - 2.0)).abs() < 0.01,
            "track 贴右内侧"
        );

        let bottom = scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 600.0, 400.0, 1.0).unwrap();
        let expected_y = 200.0 - top.thumb_h; // travel = ch - thumb_h
        assert!(
            (bottom.thumb_y - expected_y).abs() < 0.01,
            "thumb_y at bottom={}",
            bottom.thumb_y
        );

        // 中途 scrollTop=200 → thumb 走一半行程。
        let mid = scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 600.0, 200.0, 1.0).unwrap();
        assert!(
            (mid.thumb_y - expected_y / 2.0).abs() < 0.5,
            "thumb_y at mid={}",
            mid.thumb_y
        );
    }

    #[test]
    pub(crate) fn thumb_min_height_clamped() {
        // 内容极大 → thumb 高被最小高度 32 兜底，且不超容器高。
        let sb = scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 100000.0, 0.0, 1.0).unwrap();
        assert!(
            (sb.thumb_h - SB_THUMB_MIN).abs() < 0.01,
            "thumb_h={}",
            sb.thumb_h
        );
    }

    #[test]
    pub(crate) fn scroll_top_clamped_to_range() {
        // scrollTop 超出 [0,maxScroll] 时 thumb 不越界。
        let over = scrollbar_geometry(0.0, 50.0, 100.0, 200.0, 600.0, 9999.0, 1.0).unwrap();
        assert!(over.thumb_y <= 50.0 + 200.0 - over.thumb_h + 0.01);
        let under = scrollbar_geometry(0.0, 50.0, 100.0, 200.0, 600.0, -100.0, 1.0).unwrap();
        assert!((under.thumb_y - 50.0).abs() < 0.01);
    }

    #[test]
    pub(crate) fn alpha_clamped() {
        let a = scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 600.0, 0.0, 2.0).unwrap();
        assert!((a.alpha - 1.0).abs() < 0.01);
        let b = scrollbar_geometry(0.0, 0.0, 100.0, 200.0, 600.0, 0.0, -1.0).unwrap();
        assert!((b.alpha - 0.0).abs() < 0.01);
    }

    /// 构造一个 overflow=scroll 容器（100×100）内含总高 500 的子树，跑 from_scene。
    pub(crate) fn overflow_scene(scroll_top: f32) -> crate::scene::SceneNode {
        use crate::binprotocol::NodeType;
        let mut kids = Vec::new();
        for i in 0..5 {
            kids.push(crate::scene::SceneNode {
                typ: NodeType::Div,
                kind: "div".into(),
                id: format!("item{}", i),
                nid: 1002,
                text: String::new(),
                props: [("height".to_string(), "100".to_string())]
                    .into_iter()
                    .collect(),
                events: vec![],
                children: vec![],
            });
        }
        let mut props: std::collections::HashMap<String, String> = [
            ("width".to_string(), "100".to_string()),
            ("height".to_string(), "100".to_string()),
            ("overflow".to_string(), "scroll".to_string()),
        ]
        .into_iter()
        .collect();
        props.insert("scroll-top".to_string(), format!("{}", scroll_top));
        crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "vp".into(),
            text: String::new(),
            nid: 1003,
            props,
            events: vec![],
            children: kids,
        }
    }

    #[test]
    pub(crate) fn from_scene_collects_measured() {
        let dl = DisplayList::from_scene(
            &overflow_scene(0.0),
            800.0,
            600.0,
            &mut crate::layout::LayoutCache::new(),
        );
        // 回流应覆盖容器 + 5 个 item（非空 id 的节点）。
        assert_eq!(
            dl.measured.len(),
            6,
            "应为 vp + 5 items 收集实测尺寸: {:?}",
            dl.measured
        );
        let item0 = dl
            .measured
            .iter()
            .find(|(id, _, _)| *id == 1002)
            .expect("item0 应在回流里");
        assert!(
            (item0.2 - 100.0).abs() < 0.5,
            "item0 实测高度应约 100，实际 {}",
            item0.2
        );
    }

    #[test]
    pub(crate) fn from_scene_emits_scrollbar_for_overflow() {
        let dl = DisplayList::from_scene(
            &overflow_scene(0.0),
            800.0,
            600.0,
            &mut crate::layout::LayoutCache::new(),
        );
        assert_eq!(dl.scrollbars.len(), 1, "溢出容器应生成一个滚动条");
        let sb = &dl.scrollbars[0];
        // 容器 100 高，内容 500 高 → thumb_h = 100*100/500 = 20 → 被最小高度 32 兜底。
        assert!(
            (sb.thumb_h - SB_THUMB_MIN).abs() < 0.01,
            "thumb_h={}",
            sb.thumb_h
        );
    }

    #[test]
    pub(crate) fn from_scene_no_scrollbar_when_no_overflow() {
        // 容器高 100，只放 1 个高 100 的子项 → 不溢出，无滚动条。
        use crate::binprotocol::NodeType;
        let vp = crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "vp".into(),
            text: String::new(),
            nid: 1004,
            props: [
                ("width".to_string(), "100".to_string()),
                ("height".to_string(), "100".to_string()),
                ("overflow".to_string(), "auto".to_string()),
            ]
            .into_iter()
            .collect(),
            events: vec![],
            children: vec![crate::scene::SceneNode {
                typ: NodeType::Div,
                kind: "div".into(),
                id: "one".into(),
                text: String::new(),
                nid: 1005,
                props: [("height".to_string(), "100".to_string())]
                    .into_iter()
                    .collect(),
                events: vec![],
                children: vec![],
            }],
        };
        let dl = DisplayList::from_scene(&vp, 800.0, 600.0, &mut crate::layout::LayoutCache::new());
        assert!(dl.scrollbars.is_empty(), "未溢出不应有滚动条");
    }

    #[test]
    pub(crate) fn hidden_overflow_draws_no_scrollbar() {
        // 回归测试：overflow:hidden 容器内容严重超高（100 高容器 + 5×100 子项），
        // 裁剪但不画滚动条。旧代码用 scrollable()（hidden=true）会错误画出一根
        // 滚轮滚不动的死滚动条，导致 vidpeek 右栏出现双滚动条。
        use crate::binprotocol::NodeType;
        let mut kids = Vec::new();
        for i in 0..5 {
            kids.push(crate::scene::SceneNode {
                typ: NodeType::Div,
                kind: "div".into(),
                id: format!("item{}", i),
                nid: 1002,
                text: String::new(),
                props: [("height".to_string(), "100".to_string())]
                    .into_iter()
                    .collect(),
                events: vec![],
                children: vec![],
            });
        }
        let vp = crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "vp".into(),
            text: String::new(),
            nid: 1003,
            props: [
                ("width".to_string(), "100".to_string()),
                ("height".to_string(), "100".to_string()),
                ("overflow".to_string(), "hidden".to_string()),
            ]
            .into_iter()
            .collect(),
            events: vec![],
            children: kids,
        };
        let dl = DisplayList::from_scene(&vp, 800.0, 600.0, &mut crate::layout::LayoutCache::new());
        assert!(
            dl.scrollbars.is_empty(),
            "overflow:hidden 即使内容溢出也不应画滚动条，实际 {} 根",
            dl.scrollbars.len()
        );
    }

    #[test]
    pub(crate) fn scrollbar_moves_with_scroll() {
        let top = DisplayList::from_scene(
            &overflow_scene(0.0),
            800.0,
            600.0,
            &mut crate::layout::LayoutCache::new(),
        );
        let mid = DisplayList::from_scene(
            &overflow_scene(200.0),
            800.0,
            600.0,
            &mut crate::layout::LayoutCache::new(),
        );
        assert_eq!(top.scrollbars.len(), 1);
        assert_eq!(mid.scrollbars.len(), 1);
        assert!(
            mid.scrollbars[0].thumb_y > top.scrollbars[0].thumb_y,
            "滚动后 thumb 应下移: {} -> {}",
            top.scrollbars[0].thumb_y,
            mid.scrollbars[0].thumb_y
        );
    }
}

#[cfg(test)]
mod text_sig_tests {
    use super::*;

    pub(crate) fn td(id: u64, text: &str, size: f32) -> TextDraw {
        TextDraw {
            id,
            text: text.into(),
            x: 0.0,
            y: 0.0,
            size,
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
        }
    }

    /// 用一组 (id,text,size) 构造"上一帧缓存"：只需签名，buffer 用空占位。
    pub(crate) fn cache_of(
        items: &[(u64, &str, f32)],
    ) -> std::collections::HashMap<u64, GlyphEntry> {
        let mut m = std::collections::HashMap::new();
        for (id, text, size) in items {
            let t = td(*id, text, *size);
            // buffer 对 plan_glyphs 的判定无影响，这里用 new 占位即可。
            let mut fs = FontSystem::new();
            m.insert(
                *id,
                GlyphEntry {
                    sig: text_sig(&t),
                    buffer: std::sync::Arc::new(Buffer::new(
                        &mut fs,
                        Metrics::new(*size, *size * 1.35),
                    )),
                    cluster_hit: crate::util::ClusterHitTable::default(), // 测试占位：未 shape，无命中表
                },
            );
        }
        m
    }

    #[test]
    pub(crate) fn sig_depends_only_on_text_and_size() {
        // 签名只看文本+字号，与 id/坐标/颜色无关——这是按 ID 复用的正确性基础。
        let a = td(1, "A", 16.0);
        let moved = TextDraw {
            id: 2,
            x: 99.0,
            y: -6.0,
            color: (255, 0, 0),
            ..a.clone()
        };
        assert_eq!(text_sig(&a), text_sig(&moved));
        assert_ne!(text_sig(&a), text_sig(&td(1, "B", 16.0))); // 内容变
        assert_ne!(text_sig(&a), text_sig(&td(1, "A", 20.0))); // 字号变
    }

    #[test]
    pub(crate) fn unchanged_texts_need_no_shape() {
        // 小幅滚动：ID 和文本都没变 → 全部复用，零 shape。
        let cache = cache_of(&[(1, "A", 16.0), (2, "B", 16.0)]);
        let cur = [td(1, "A", 16.0), td(2, "B", 16.0)];
        let (shaped, evicted) = plan_glyphs(&cur, &cache);
        assert!(shaped.is_empty(), "未变文本应零 shape");
        assert!(evicted.is_empty());
    }

    #[test]
    pub(crate) fn scroll_boundary_shapes_only_new_item() {
        // 虚拟列表跨 item 边界：滚出 "a"、滚入 "c"，"b" 未变 →
        // 只有 "c" 需要 shape，"a" 被淘汰，"b" 复用。
        let cache = cache_of(&[(1, "A", 16.0), (2, "B", 16.0)]);
        let cur = [td(2, "B", 16.0), td(3, "C", 16.0)];
        let (shaped, evicted) = plan_glyphs(&cur, &cache);
        assert_eq!(shaped, vec![1], "只有滚入的 c 需要 shape");
        assert_eq!(evicted, vec![1u64], "滚出的 a 应被淘汰");
    }

    #[test]
    pub(crate) fn content_change_shapes_only_changed_item() {
        // 某一项文本变化：只有该项重新 shape，其余复用。
        let cache = cache_of(&[(1, "A", 16.0), (2, "B", 16.0)]);
        let cur = [td(1, "A", 16.0), td(2, "B2", 16.0)];
        let (shaped, evicted) = plan_glyphs(&cur, &cache);
        assert_eq!(shaped, vec![1], "内容变的 b 需重新 shape");
        assert!(evicted.is_empty());
    }

    #[test]
    pub(crate) fn reorder_keeps_identity() {
        // 顺序变化但 ID+内容不变（如 For 重排）：全部复用，零 shape——
        // 这正是整段签名方案会误判为全量重建的场景。
        let cache = cache_of(&[(1, "A", 16.0), (2, "B", 16.0)]);
        let cur = [td(2, "B", 16.0), td(1, "A", 16.0)];
        let (shaped, evicted) = plan_glyphs(&cur, &cache);
        assert!(shaped.is_empty(), "重排不应触发 shape");
        assert!(evicted.is_empty());
    }

    #[test]
    pub(crate) fn cold_cache_shapes_all() {
        let cache = cache_of(&[]);
        let cur = [td(1, "A", 16.0), td(2, "B", 16.0)];
        let (shaped, evicted) = plan_glyphs(&cur, &cache);
        assert_eq!(shaped, vec![0, 1]);
        assert!(evicted.is_empty());
    }

    #[test]
    pub(crate) fn gradient_spans_change_signature_for_reshaping() {
        // 同一文本/字号，仅渐变分段颜色不同 → 签名必须不同，否则 span 不会更新。
        let mut a = td(9, "func", 13.0);
        a.spans = vec![
            ("fun".into(), (197, 134, 192)),
            ("c".into(), (212, 212, 212)),
        ];
        let mut b = td(9, "func", 13.0);
        b.spans = vec![("fun".into(), (255, 0, 0)), ("c".into(), (0, 0, 255))];
        assert_ne!(text_sig(&a), text_sig(&b), "渐变颜色变化应触发重新 shape");

        // 坐标移动不影响签名（滚动零 shape）。
        let moved = TextDraw {
            x: 99.0,
            y: -6.0,
            ..a.clone()
        };
        assert_eq!(text_sig(&a), text_sig(&moved));
    }

    #[test]
    pub(crate) fn gradient_model_builds_for_linear_gradient() {
        let g = crate::text_effects::parse_linear_gradient(
            "linear-gradient(90deg, #ff0000 0%, #0000ff 100%)",
        )
        .unwrap();
        // 90°=向右；盒子 200x100。归一化模型应给出方向（1,0）与 2 个色标。
        let m = gradient_model(&g, 200.0, 100.0).unwrap();
        assert!((m.dx - 1.0).abs() < 1e-6 && m.dy.abs() < 1e-6);
        assert_eq!(m.stops.len(), 2);
        assert!((m.stops[0][0] - 0.0).abs() < 1e-6);
        assert!((m.stops[1][0] - 1.0).abs() < 1e-6);
        // 退化盒子不出模型。
        assert!(gradient_model(&g, 0.0, 100.0).is_none());
    }

    #[test]
    pub(crate) fn fit_rect_matches_object_fit_semantics() {
        use super::ObjectFit;
        // fill：铺满盒子。
        let (d, uv) = fit_rect(100.0, 50.0, ObjectFit::Fill, 0.0, 0.0, 200.0, 200.0);
        assert_eq!(d, [0.0, 0.0, 200.0, 200.0]);
        assert_eq!(uv, [0.0, 0.0, 100.0, 50.0]);
        // contain：2:1 源放 1:1 盒 → 高度受限，水平居中。
        let (d, _) = fit_rect(100.0, 50.0, ObjectFit::Contain, 0.0, 0.0, 100.0, 100.0);
        assert!((d[3] - 50.0).abs() < 1e-6 && (d[2] - 100.0).abs() < 1e-6);
        assert!((d[1] - 25.0).abs() < 1e-6);
        // cover：2:1 源盖 1:1 盒 → 宽度溢出，水平居中（溢出由 scissor 裁）。
        let (d, _) = fit_rect(100.0, 50.0, ObjectFit::Cover, 0.0, 0.0, 100.0, 100.0);
        assert!((d[2] - 200.0).abs() < 1e-6 && (d[0] + 50.0).abs() < 1e-6);
    }

    #[test]
    pub(crate) fn from_scene_inherits_gradient_from_parent_to_text() {
        // 模拟编辑器代码行：<span gradient-text="1" bg=linear-gradient(...)>文本</span>。
        // 验证父 span 解析出的渐变能传到文本子节点并生成着色分段（三端统一的核心链路）。
        use crate::binprotocol::NodeType;
        let text = crate::scene::SceneNode {
            typ: NodeType::Text,
            kind: String::new(),
            id: "code-text".into(),
            nid: 1006,
            text: "ab".into(),
            props: Default::default(),
            events: vec![],
            children: vec![],
        };
        let mut props = std::collections::HashMap::new();
        props.insert("gradient-text".into(), "1".into());
        props.insert(
            "bg".into(),
            "linear-gradient(90deg, #ff0000 0ch 1ch, #0000ff 1ch 2ch)".into(),
        );
        props.insert("white-space".into(), "pre".into());
        let span = crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "span".into(),
            id: "code-line".into(),
            nid: 1007,
            text: String::new(),
            props,
            events: vec![],
            children: vec![text],
        };
        let dl =
            DisplayList::from_scene(&span, 800.0, 600.0, &mut crate::layout::LayoutCache::new());
        let td = dl
            .texts
            .iter()
            .find(|t| t.id == 1006)
            .expect("文本节点应进入 DisplayList");
        assert_eq!(td.spans.len(), 2, "应按 ch 边界切成两段: {:?}", td.spans);
        assert_eq!(td.spans[0], ("a".to_string(), (255, 0, 0)));
        assert_eq!(td.spans[1], ("b".to_string(), (0, 0, 255)));
    }

    /// 审查 P1 回归：行高参与 Buffer 的 Metrics::new，必须纳入 text_sig。
    /// 旧实现省略 line_height——仅改行高会命中旧 Buffer（旧 Metrics），
    /// 行盒基线不更新。缓存的是完整 Buffer 而非字形轮廓，故签名必须包含行高。
    #[test]
    fn line_height_in_text_sig_forces_reshaping() {
        let a = td(1, "hello", 20.0); // line_height = 0（默认 1.35×size）
        let mut b = td(1, "hello", 20.0);
        b.line_height = 30.0;
        assert_ne!(
            text_sig(&a),
            text_sig(&b),
            "line-height 变化必须改变 text_sig 以重建 Buffer"
        );
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;

    /// 集成回归：浮层内容必须与主树分层绘制（替代旧的事后掩码剔除）。
    /// 直接跑完整 from_scene 流程，验证 layer 边界把主树文字与浮层文字分开——
    /// 绘制端按层交替画 quad→text，上层面板天然遮挡下层文字，无需掩码。
    /// 这是从「按矩形事后剔除字形」转向「按 z 顺序分层绘制」的架构回归。
    #[test]
    fn overlay_panel_hides_covered_main_text() {
        use crate::binprotocol::NodeType;
        use crate::scene::SceneNode;
        let mk_text = |nid: u64, text: &str, left: &str, top: &str| SceneNode {
            typ: NodeType::Text,
            kind: "#text".into(),
            id: String::new(),
            nid,
            text: text.into(),
            props: [("font-size", "16"), ("color", "#ffffff"),
                    ("white-space", "nowrap"), ("width", "200"),
                    ("position", "absolute"), ("left", left), ("top", top)]
                .into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            events: vec![],
            children: vec![],
        };
        // 主树标题文字，绝对定位在 (20,20)，单行。
        let title = mk_text(4002, "08 Tooltip 标题文字", "20", "20");
        // popover 浮层：absolute 覆盖 (100,0)-(200,60)，只压住标题文字的右半段，
        // bg 不透明，无 anchor → emit 用布局原点。左半段文字应继续保持可见。
        let panel = hit_node(4003, "popover", &[
            ("width", "100"), ("height", "60"),
            ("bg", "#1e1e1ef2"), ("position", "absolute"), ("left", "100"), ("top", "0"),
        ], &[], vec![mk_text(4004, "提示气泡内容", "10", "40")]);
        let root = SceneNode {
            typ: NodeType::Div, kind: "div".into(), id: String::new(), nid: 4000,
            text: String::new(), props: std::collections::HashMap::new(),
            events: vec![], children: vec![title, panel],
        };
        let dl = DisplayList::from_scene(&root, 800.0, 600.0, &mut crate::layout::LayoutCache::new());
        assert!(dl.shapes.iter().any(|ss| ss.bg_present && ss.alpha >= 0.85),
            "应有不透明浮层面板 shape");
        // 分层边界：3 层（主树 / scrim / 浮层内容），且末项覆盖全部 texts/shapes。
        assert_eq!(dl.text_layer_ends.len(), 3, "应有 3 个 text 层边界");
        assert_eq!(dl.shape_layer_ends.len(), 3, "应有 3 个 shape 层边界");
        assert_eq!(*dl.text_layer_ends.last().unwrap(), dl.texts.len(), "末层边界应覆盖全部文字");
        assert_eq!(*dl.shape_layer_ends.last().unwrap(), dl.shapes.len(), "末层边界应覆盖全部图元");
        // 主树文字（4002）落在 layer 0（[0, text_layer_ends[0])），
        // 浮层文字（4004）落在最后一层（>= text_layer_ends[1]）。
        let main_pos = dl.texts.iter().position(|t| t.id == 4002).expect("主树文字应保留");
        let overlay_pos = dl.texts.iter().position(|t| t.id == 4004).expect("浮层文字应保留");
        assert!(main_pos < dl.text_layer_ends[0], "主树文字应在 layer 0");
        assert!(overlay_pos >= dl.text_layer_ends[1], "浮层文字应在上层");
    }

    /// Tooltip 浮层(gx-role=tooltip)必须与 popover 共用锚点浮层协议：
    /// 归一化为 popover 后脱离 flex 文档流、按 gx-anchor 定位、顶层绘制。
    /// 回归：旧实现 gx_role("tooltip") 返回 ""，Tooltip 退化为普通 flex 子元素
    /// 参与主树布局，气泡出现在 trigger 下方并撑高整行。
    #[test]
    fn tooltip_role_normalizes_to_popover() {
        let tip = hit_node(3001, "tooltip", &[], &[], vec![]);
        assert_eq!(gx_role(&tip), "popover", "tooltip 应归一化为 popover");
        assert!(is_overlay(&tip), "tooltip 必须是浮层（脱离 flex 文档流）");
        assert!(is_popover(&tip), "tooltip 必须走 popover 锚点定位/顶层绘制");
        assert!(is_content_overlay(&tip));
        // 大小写/空白容错
        let tip2 = hit_node(3002, "  ToolTip  ", &[], &[], vec![]);
        assert_eq!(gx_role(&tip2), "popover");
    }

    /// TimePicker 菜单(gx-role=timepicker-menu)同 Tooltip，必须归一化为 popover：
    /// 否则退化为普通 flex 子元素参与主树布局，展开时把下方内容撑开/推移。
    #[test]
    fn timepicker_menu_role_normalizes_to_popover() {
        let menu = hit_node(3010, "timepicker-menu", &[], &[], vec![]);
        assert_eq!(gx_role(&menu), "popover", "timepicker-menu 应归一化为 popover");
        assert!(is_overlay(&menu), "timepicker-menu 必须是浮层（脱离 flex 文档流）");
        assert!(is_popover(&menu), "timepicker-menu 必须走 popover 锚点定位/顶层绘制");
        assert!(is_content_overlay(&menu));
        // 大小写/空白容错
        let menu2 = hit_node(3011, "  TimePicker-Menu  ", &[], &[], vec![]);
        assert_eq!(gx_role(&menu2), "popover");
    }

    #[test]
    pub(crate) fn place_bottom_start() {
        let (x, y) = place_overlay(
            100.0,
            200.0,
            80.0,
            30.0,
            120.0,
            60.0,
            "bottom-start",
            8.0,
            800.0,
            600.0,
        );
        assert_eq!(x, 100.0);
        assert_eq!(y, 238.0); // 200+30+8
    }

    #[test]
    pub(crate) fn place_bottom_center() {
        let (x, _y) = place_overlay(
            100.0,
            200.0,
            100.0,
            30.0,
            120.0,
            60.0,
            "bottom-center",
            8.0,
            800.0,
            600.0,
        );
        assert_eq!(x, 90.0); // 100 + (100-120)/2
    }

    #[test]
    pub(crate) fn place_flip_to_top() {
        // 锚点靠近底部，下方放不下 → 翻到 top。
        let (x, y) = place_overlay(
            100.0,
            520.0,
            80.0,
            30.0,
            120.0,
            60.0,
            "bottom-start",
            8.0,
            800.0,
            600.0,
        );
        assert_eq!(x, 100.0);
        assert_eq!(y, 452.0); // 520 - 8 - 60
    }

    #[test]
    pub(crate) fn place_end_align() {
        let (x, _) = place_overlay(
            100.0,
            200.0,
            100.0,
            30.0,
            60.0,
            60.0,
            "bottom-end",
            8.0,
            800.0,
            600.0,
        );
        assert_eq!(x, 140.0); // 100+100-60
    }

    #[test]
    pub(crate) fn place_centered_modal() {
        let (x, y) = place_centered(200.0, 100.0, 800.0, 600.0);
        assert_eq!(x, 300.0);
        assert_eq!(y, 250.0);
        // 超画布时 clamp 后贴左上。
        let (x, y) = place_centered(900.0, 500.0, 800.0, 600.0);
        assert_eq!(x, 0.0);
        assert_eq!(y, 50.0);
    }

    /// 回归：GRX3 帧所有节点的字符串 id 都是空串，浮层坐标覆盖表必须按
    /// 整数 nid 区分，否则 scrim/modal/portal 全落到 "" 槽互相覆盖——
    /// 表现为遮罩起点错位到面板、浮层文字挤在一起（skia-gallery 实测 bug）。
    #[test]
    pub(crate) fn overlay_key_uses_nid_when_string_id_empty() {
        use crate::scene::SceneNode;
        fn node(nid: u64, id: &str) -> SceneNode {
            SceneNode {
                typ: NodeType::Div, kind: "div".into(),
                id: id.to_string(), nid,
                text: String::new(), props: std::collections::HashMap::new(),
                events: vec![], children: vec![],
            }
        }
        // GRX3：不同 nid、id 全空 → key 必须不同
        let a = node(5, "");
        let b = node(6, "");
        let c = node(7, "");
        assert_ne!(ov_key(&a), ov_key(&b), "不同 nid 的空 id 节点 key 必须不同");
        assert_ne!(ov_key(&b), ov_key(&c), "不同 nid 的空 id 节点 key 必须不同");
        assert_eq!(ov_key(&a), ov_key(&node(5, "")), "同 nid key 稳定");
        // GRX1 兜底：nid=0、id 非空 → 用字符串 id 区分
        let g1 = node(0, "modal-1");
        let g2 = node(0, "portal-1");
        assert_ne!(ov_key(&g1), ov_key(&g2), "GRX1 应回退到字符串 id");
    }

    fn hit_node(nid: u64, role: &str, props: &[(&str, &str)], events: &[&str], children: Vec<crate::scene::SceneNode>) -> crate::scene::SceneNode {
        use crate::binprotocol::NodeType;
        let mut p: std::collections::HashMap<String, String> = props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        p.insert("gx-role".into(), role.into());
        crate::scene::SceneNode {
            typ: NodeType::Div, kind: "div".into(), id: String::new(), nid,
            text: String::new(), props: p,
            events: events.iter().map(|s| s.to_string()).collect(),
            children,
        }
    }

    /// 回归：下拉菜单展开时，点击菜单项必须命中 select-option 而不是全屏 scrim。
    /// 旧逻辑用节点自身 gx-role 判 is_overlay：scrim 是全屏 overlay 优先级最高，
    /// select-option 不在 overlay 角色集合被归为普通内容，点击永远命中 scrim → 只关菜单不选值。
    /// 修复后浮层遍（含 popover 子树）写的 hitbox 都是高优先级，浮层内按面积决胜，
    /// 小菜单项胜过大 scrim。
    #[test]
    fn hit_prefers_menu_option_over_scrim() {
        use crate::binprotocol::NodeType;
        use crate::scene::SceneNode;
        // 主树：一个普通按钮（低优先级），不参与展开态命中。
        let main_btn = hit_node(
            2001, "button",
            &[("width", "80"), ("height", "30"), ("position", "absolute"), ("left", "10"), ("top", "10")],
            &["onClick"], vec![],
        );
        // scrim：全屏遮罩，带 onClick 关闭浮层。
        let scrim = hit_node(
            2002, "scrim",
            &[("width", "800"), ("height", "600")],
            &["onClick"], vec![],
        );
        // popover 内的菜单项：绝对定位于 (100,100)，尺寸 100x30，带 onClick 选中。
        let option = hit_node(
            2003, "select-option",
            &[("width", "100"), ("height", "30"), ("position", "absolute"), ("left", "100"), ("top", "100")],
            &["onClick"], vec![],
        );
        let popover = hit_node(
            2004, "popover",
            &[("width", "120"), ("height", "80"), ("position", "absolute"), ("left", "90"), ("top", "90")],
            &[], vec![option],
        );
        let root = SceneNode {
            typ: NodeType::Div, kind: "div".into(), id: String::new(), nid: 1,
            text: String::new(), props: std::collections::HashMap::new(),
            events: vec![], children: vec![main_btn, scrim, popover],
        };
        let dl = DisplayList::from_scene(&root, 800.0, 600.0, &mut crate::layout::LayoutCache::new());

        // 菜单项 hitbox 必须被标记为高优先级（h.6=true），才可能与 scrim 同组决胜。
        let opt_hb = dl.hitboxes.iter().find(|h| h.4 == 2003).expect("菜单项应进入 hitbox");
        assert!(opt_hb.6, "popover 子树内的菜单项 hitbox 应为高优先级");

        // 菜单项实际位于 (190,190)-(290,220)（popover 原点 90,90 + 相对 left/top 100,100）。
        // 点击其中心 (240,205)：应命中 2003，而不是全屏 scrim 2002。
        let hit = dl.hit(240.0, 205.0).expect("应命中某节点");
        assert_eq!(hit.4, 2003, "点击菜单项应命中 select-option(2003), 实际命中 nid={}", hit.4);

        // 点击菜单外、scrim 覆盖区 (400,400)：应命中 scrim 关闭浮层。
        let hit2 = dl.hit(400.0, 400.0).expect("应命中 scrim");
        assert_eq!(hit2.4, 2002, "点击空白遮罩区应命中 scrim(2002), 实际 nid={}", hit2.4);
    }

    /// 阶段 1a：统一绘制序列覆盖完整性与层内 Paint Order。
    /// commands 必须一一覆盖 shapes/texts（Quad 数=shapes、Text 数=texts），
    /// 恰好 3 个 LayerEnd；主树文字落在层 0、浮层文字落在层 2；浮层面板
    /// 的 Quad 命令排在浮层文字的 Text 命令之前——这正是旧「quad/text 平行
    /// 数组」无法表达、阶段 1b Scheduler 要按序列执行的核心顺序语义。
    #[test]
    fn command_stream_covers_pools_and_orders_layers() {
        use crate::binprotocol::NodeType;
        use crate::scene::SceneNode;
        let mk_text = |nid: u64, text: &str, left: &str, top: &str| SceneNode {
            typ: NodeType::Text, kind: "#text".into(), id: String::new(), nid,
            text: text.into(),
            props: [("left", left), ("top", top)].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            events: vec![], children: vec![],
        };
        let title = mk_text(4002, "主树标题", "20", "20");
        let panel = hit_node(4003, "popover", &[
            ("width", "100"), ("height", "60"), ("bg", "#1e1e1ef2"),
            ("position", "absolute"), ("left", "100"), ("top", "0"),
        ], &[], vec![mk_text(4004, "浮层内容", "10", "40")]);
        let root = SceneNode {
            typ: NodeType::Div, kind: "div".into(), id: String::new(), nid: 4000,
            text: String::new(), props: std::collections::HashMap::new(),
            events: vec![], children: vec![title, panel],
        };
        let dl = DisplayList::from_scene(&root, 800.0, 600.0, &mut crate::layout::LayoutCache::new());

        // 覆盖完整性：每类命令数恰好等于对应数据池长度。
        let quad_n = dl.commands.iter().filter(|c| matches!(c, PaintCommand::Quad(_))).count();
        let text_n = dl.commands.iter().filter(|c| matches!(c, PaintCommand::Text(_))).count();
        let end_n = dl.commands.iter().filter(|c| matches!(c, PaintCommand::LayerEnd)).count();
        assert_eq!(quad_n, dl.shapes.len(), "Quad 命令应一一覆盖 shapes");
        assert_eq!(text_n, dl.texts.len(), "Text 命令应一一覆盖 texts");
        assert_eq!(end_n, 3, "应有 3 个 LayerEnd 层标记");

        // 索引合法性：每个 Quad/Text 索引都落在对应池范围内。
        for c in &dl.commands {
            match *c {
                PaintCommand::Quad(i) => assert!(i < dl.shapes.len(), "Quad 索引越界: {}", i),
                PaintCommand::Text(i) => assert!(i < dl.texts.len(), "Text 索引越界: {}", i),
                PaintCommand::LayerEnd => {}
            }
        }

        // 层归属：主树文字(4002)在第一个 LayerEnd 之前，浮层文字(4004)在第二个之后。
        let first_end = dl.commands.iter().position(|c| matches!(c, PaintCommand::LayerEnd)).unwrap();
        let second_end = dl.commands[first_end + 1..]
            .iter().position(|c| matches!(c, PaintCommand::LayerEnd)).unwrap() + first_end + 1;
        let main_text_pos = dl.commands.iter().position(|c| matches!(c, PaintCommand::Text(i) if dl.texts[*i].id == 4002)).unwrap();
        let overlay_text_pos = dl.commands.iter().position(|c| matches!(c, PaintCommand::Text(i) if dl.texts[*i].id == 4004)).unwrap();
        assert!(main_text_pos < first_end, "主树文字应落在层 0");
        assert!(overlay_text_pos > second_end, "浮层文字应落在层 2");

        // 层内顺序：浮层面板 Quad 必须排在浮层文字 Text 之前（quad 先画→文字后叠加）。
        let panel_quad_pos = dl.commands[second_end..].iter().position(|c| {
            matches!(c, PaintCommand::Quad(i) if dl.shapes[*i].bg_present && dl.shapes[*i].alpha >= 0.85)
        }).map(|p| p + second_end).expect("浮层面板应有 Quad 命令");
        assert!(panel_quad_pos < overlay_text_pos, "浮层面板 Quad 应排在浮层文字之前");
    }

    /// 阶段 1a：emit 缓存命中路径产出的 Paint Order 必须与全量 emit 逐命令一致。
    /// 这是 commands 缓存段「全局索引⇄相对索引」平移正确性的回归锁——若重映射
    /// 错位，缓存命中帧的文字/图元顺序会与首帧不一致（表现为偶发浮层遮挡错乱）。
    #[test]
    fn command_stream_cache_hit_matches_full_emit() {
        use crate::binprotocol::NodeType;
        use crate::scene::SceneNode;
        fn page() -> SceneNode {
            let text = SceneNode {
                typ: NodeType::Text, kind: "#text".into(), id: String::new(), nid: 2,
                text: "hi".into(),
                props: [("left", "10"), ("top", "10")].iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
                events: vec![], children: vec![],
            };
            let mut props: std::collections::HashMap<String, String> =
                [("bg", "#fff"), ("width", "100"), ("height", "40")].iter()
                    .map(|(k, v)| (k.to_string(), v.to_string())).collect();
            props.insert("id".into(), "p".into());
            SceneNode {
                typ: NodeType::Div, kind: "div".into(), id: "p".into(), nid: 1,
                text: String::new(), props, events: vec![], children: vec![text],
            }
        }
        let mut cache = crate::layout::LayoutCache::new();
        let _ = DisplayList::from_scene(&page(), 800.0, 600.0, &mut cache); // rebuild + 存槽
        let _ = DisplayList::from_scene(&page(), 800.0, 600.0, &mut cache); // miss + 存槽
        let c = DisplayList::from_scene(&page(), 800.0, 600.0, &mut cache); // hit
        assert!(cache.emit.hits >= 1, "静态场景应命中 emit 缓存");

        let fresh = DisplayList::from_scene(&page(), 800.0, 600.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(c.commands.len(), fresh.commands.len(), "缓存命中与全量的命令数应一致");
        assert_eq!(c.commands, fresh.commands, "缓存命中与全量的绘制序列应逐命令一致");
    }
}

#[cfg(test)]
mod clip_tests {
    use super::*;

    #[test]
    pub(crate) fn intersect_clips() {
        let a = Some((0.0, 0.0, 100.0, 50.0));
        let b = Some((20.0, 10.0, 60.0, 60.0));
        assert_eq!(clip_intersect(a, b), Some((20.0, 10.0, 60.0, 40.0)));
    }

    #[test]
    pub(crate) fn intersect_with_none() {
        let a = Some((0.0, 0.0, 100.0, 50.0));
        assert_eq!(clip_intersect(a, None), a);
        assert_eq!(clip_intersect(None, a), a);
    }

    #[test]
    pub(crate) fn reject_and_rect() {
        let c = Some((0.0, 0.0, 100.0, 50.0));
        assert!(clip_rejects(c, 0.0, -40.0, 100.0, 30.0)); // 滚出上方
        assert!(!clip_rejects(c, 0.0, 40.0, 100.0, 30.0)); // 部分在内
        assert_eq!(
            clip_rect_xywh(c, 0.0, 40.0, 100.0, 30.0),
            Some((0.0, 40.0, 100.0, 10.0))
        );
        assert_eq!(clip_rect_xywh(c, 0.0, -40.0, 100.0, 30.0), None);
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    pub(crate) fn sel_props() -> std::collections::HashMap<String, String> {
        let mut p = std::collections::HashMap::new();
        p.insert("selection-range".into(), "2:5".into());
        p.insert(
            "&::selection".into(),
            "{\"bg\":\"#264f7880\",\"color\":\"#ffffff\"}".into(),
        );
        p
    }

    #[test]
    pub(crate) fn parse_selection_reads_range_and_colors() {
        let sel = parse_selection(&sel_props()).expect("应解析出选区");
        assert_eq!((sel.start, sel.end), (2, 5));
        assert_eq!(sel.bg.3, 0x80, "半透明 alpha 应保留");
        assert_eq!(sel.color, Some((255, 255, 255)));
    }

    #[test]
    pub(crate) fn parse_selection_rejects_missing_or_bad() {
        let empty = std::collections::HashMap::new();
        assert!(parse_selection(&empty).is_none());
        let mut bad = sel_props();
        bad.insert("selection-range".into(), "5:2".into());
        assert!(parse_selection(&bad).is_none(), "start>=end 应视为无选区");
    }

    #[test]
    pub(crate) fn selection_px_range_matches_measure() {
        let ascii = selection_px_range("abcdef", 2, 5, 10.0);
        assert!(
            (ascii.0 - 11.2).abs() < 0.01,
            "2*0.56*10=11.2, got {:?}",
            ascii
        );
        assert!(
            (ascii.1 - 28.0).abs() < 0.01,
            "5*0.56*10=28, got {:?}",
            ascii
        );
        let cjk = selection_px_range("你ab好", 1, 3, 10.0);
        assert!((cjk.0 - 10.0).abs() < 0.01, "CJK 首字 1em, got {:?}", cjk);
    }

    #[test]
    pub(crate) fn selection_in_text_sig_forces_reshaping() {
        let base = TextDraw {
            id: 5,
            text: "abcd".into(),
            x: 0.0,
            y: 0.0,
            size: 13.0,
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
        let mut a = base.clone();
        let mut b = base;
        a.selection = Some(SelectionDraw {
            start: 1,
            end: 3,
            bg: (38, 79, 120, 128),
            color: Some((255, 255, 255)),
        });
        b.selection = Some(SelectionDraw {
            start: 2,
            end: 4,
            bg: (38, 79, 120, 128),
            color: Some((255, 255, 255)),
        });
        assert_ne!(text_sig(&a), text_sig(&b), "选区区间变化应触发重排");
    }

    pub(crate) fn font_props(stack: &str) -> std::collections::HashMap<String, String> {
        let mut p = std::collections::HashMap::new();
        p.insert("font-family".into(), stack.into());
        p
    }

    #[test]
    pub(crate) fn font_family_maps_monospace_stack() {
        // Editor 等宽栈：本机无 SFMono/Menlo/Consolas（精简 CI）时，
        // 按 monospace 意图兜底到本机存在的等宽族 DejaVu Sans Mono。
        // Windows/macOS 上若这些族名存在则会命中真实族名（见 resolve_family_stack_with 表驱动测试）。
        let f = parse_font_family(&font_props(
            "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
        ));
        assert_eq!(f.as_deref(), Some("DejaVu Sans Mono"));
    }

    #[test]
    pub(crate) fn font_family_sans_stack_uses_default() {
        let f = parse_font_family(&font_props("system-ui, -apple-system, sans-serif"));
        assert!(f.is_none(), "纯 sans 栈应沿用默认 SansSerif");
        assert!(parse_font_family(&font_props("")).is_none());
    }

    #[test]
    pub(crate) fn font_family_concrete_name_passthrough() {
        // Menlo 在本机（精简 CI）通常不存在 → 走 monospace 兜底到本机真实等宽族。
        let f = parse_font_family(&font_props("Menlo, monospace"));
        assert_eq!(f.as_deref(), Some("DejaVu Sans Mono"), "Menlo 缺失时兜底本机等宽族");

        // 本机真实存在的具体族名应被采用（CSS 字体栈语义：取第一个存在的族名）。
        // Liberation Sans 是主流 Linux 字体，沙箱/CI 普遍安装；用真实族名而非
        // 虚构族名，避免把"缺失族名"误当 passthrough 成功。
        let f2 = parse_font_family(&font_props("Liberation Sans, sans-serif"));
        assert_eq!(
            f2.as_deref(),
            Some("Liberation Sans"),
            "本机存在的具体族名应原样采用"
        );
    }

    #[test]
    pub(crate) fn font_family_missing_concrete_falls_back() {
        // 不存在的具体族名不应被透传（否则绘制端拿到无效族名回退默认字体，
        // 与测量端口径不一致）——应按 monospace 意图兜底到本机真实等宽族。
        let f = parse_font_family(&font_props("Fira Code, monospace"));
        assert_eq!(
            f.as_deref(),
            Some("DejaVu Sans Mono"),
            "缺失的具体族名应兜底到本机存在的等宽族，而非透传无效名"
        );
    }

    #[test]
    pub(crate) fn font_family_in_text_sig_forces_reshaping() {
        let base = TextDraw {
            id: 5,
            text: "abcd".into(),
            x: 0.0,
            y: 0.0,
            size: 13.0,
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
        let mut mono = base.clone();
        mono.family = Some("DejaVu Sans Mono".into());
        assert_ne!(
            text_sig(&base),
            text_sig(&mono),
            "字体族变化应触发重新 shape"
        );
    }
}

#[cfg(test)]
mod sticky_tests {
    use super::*;
    use crate::binprotocol::NodeType;
    use crate::style::{Overflow, Position, Style};

    fn sticky_style(top: f32) -> Style {
        let mut st = Style::default();
        st.position = Position::Sticky;
        st.inset = [top, f32::NAN, f32::NAN, f32::NAN];
        st
    }

    #[test]
    fn sticky_top_clamps_to_viewport() {
        // 视口 (0,0,100,60)，sticky top=10，自然 y=-20 → 吸附到 10。
        let st = sticky_style(10.0);
        let (x, y) = sticky_adjust(&st, Some((0.0, 0.0, 100.0, 60.0)), 5.0, -20.0, 50.0, 20.0);
        assert!((x - 5.0).abs() < 0.01, "水平未声明 inset 不应改动 x");
        assert!((y - 10.0).abs() < 0.01, "应吸附到视口顶 + 10, y={}", y);
    }

    #[test]
    fn sticky_no_scroll_keeps_natural() {
        // 自然 y=40 在吸附线 10 之下 → 保持原位（未滚到阈值）。
        let st = sticky_style(10.0);
        let (_, y) = sticky_adjust(&st, Some((0.0, 0.0, 100.0, 60.0)), 0.0, 40.0, 50.0, 20.0);
        assert!((y - 40.0).abs() < 0.01, "未到阈值应保持自然位置, y={}", y);
    }

    #[test]
    fn sticky_without_overflow_viewport_is_noop() {
        // 无 overflow 祖先（parent_clip=None）→ 退化为 relative，不吸附。
        let st = sticky_style(10.0);
        let (x, y) = sticky_adjust(&st, None, 7.0, -99.0, 50.0, 20.0);
        assert!((x - 7.0).abs() < 0.01 && (y + 99.0).abs() < 0.01);
    }

    #[test]
    fn sticky_bottom_clamps() {
        // bottom=5，视口高 60，自身高 20 → 吸附到 60-5-20=35。
        let mut st = Style::default();
        st.position = Position::Sticky;
        st.inset = [f32::NAN, f32::NAN, 5.0, f32::NAN];
        let (_, y) = sticky_adjust(&st, Some((0.0, 0.0, 100.0, 60.0)), 0.0, 100.0, 50.0, 20.0);
        assert!((y - 35.0).abs() < 0.01, "应吸附到视口底 - 5 - 20, y={}", y);
    }

    #[test]
    fn parse_position_sticky() {
        let node = crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: String::new(),
            nid: 1,
            text: String::new(),
            props: [("position".to_string(), " sticky ".to_string())]
                .into_iter()
                .collect(),
            events: vec![],
            children: vec![],
        };
        assert_eq!(crate::style::parse_style(&node).position, Position::Sticky);
    }

    /// 端到端：overflow 容器 scroll-top=60，含 4 个高 40 子块；第 2 个 sticky
    /// top=10、bg=#ff0000。滚动后其绘制形状 y 应≈10（视口顶 + top）。
    fn sticky_scene(scroll_top: f32) -> crate::scene::SceneNode {
        let mut kids = Vec::new();
        for i in 0..4 {
            let mut props: std::collections::HashMap<String, String> = [
                ("height".to_string(), "40".to_string()),
                ("bg".to_string(), "#00ff00".to_string()),
            ]
            .into_iter()
            .collect();
            if i == 1 {
                props.insert("position".into(), "sticky".into());
                props.insert("top".into(), "10".into());
                props.insert("bg".into(), "#ff0000".into());
            }
            kids.push(crate::scene::SceneNode {
                typ: NodeType::Div,
                kind: "div".into(),
                id: format!("item{}", i),
                nid: 2000 + i as u64,
                text: String::new(),
                props,
                events: vec![],
                children: vec![],
            });
        }
        let mut props: std::collections::HashMap<String, String> = [
            ("width".to_string(), "100".to_string()),
            ("height".to_string(), "60".to_string()),
            ("overflow".to_string(), "scroll".to_string()),
            ("scroll-top".to_string(), format!("{}", scroll_top)),
        ]
        .into_iter()
        .collect();
        crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "vp".into(),
            text: String::new(),
            nid: 1999,
            props,
            events: vec![],
            children: kids,
        }
    }

    fn sticky_shape_y(scroll_top: f32) -> f32 {
        let dl = DisplayList::from_scene(
            &sticky_scene(scroll_top),
            800.0,
            600.0,
            &mut crate::layout::LayoutCache::new(),
        );
        // 找 bg = #ff0000 (255,0,0) 的 shape
        let shapes: Vec<&ShapeDraw> = dl
            .shapes
            .iter()
            .filter(|s| s.bg_present && s.bg == (255, 0, 0))
            .collect();
        assert_eq!(shapes.len(), 1, "应只有一个红色 sticky shape");
        shapes[0].y
    }

    #[test]
    fn from_scene_sticky_sticks_when_scrolled() {
        // scrollTop=60：第 2 块自然 y=40-60=-20 → 吸附到视口顶 + top = 10。
        let y = sticky_shape_y(60.0);
        assert!((y - 10.0).abs() < 1.0, "滚动后 sticky 应吸附到 y≈10, got {}", y);
    }

    #[test]
    fn from_scene_sticky_natural_when_not_scrolled() {
        // scrollTop=0：自然 y=40，吸附线 10 → 保持 40。
        let y = sticky_shape_y(0.0);
        assert!((y - 40.0).abs() < 1.0, "未滚动 sticky 应保持 y≈40, got {}", y);
    }

    #[test]
    fn sticky_parent_block_clamps_sticky_offset() {
        // 视口顶吸附线=10；父块滚动后顶 -15、高 40，自身高 20 → 顶最多 5。
        let st = sticky_style(10.0);
        let (_, y) = sticky_adjust_cb(
            &st,
            Some((0.0, 0.0, 100.0, 60.0)),
            Some((0.0, -15.0, 100.0, 40.0)),
            5.0,
            10.0,
            50.0,
            20.0,
        );
        assert!((y - 5.0).abs() < 0.01, "吸附到 10 会超出父块底，应被夹到 5, got {}", y);
    }

    /// 端到端：滚动容器 vp(高 60) 内 wrapper(高 40)，sticky 在 wrapper 内
    /// 自然 y=20、高 20、top=10。scrollTop=40 时 wrapper 滚出视口，sticky
    /// 必须随父块离开（y≈-20），而不是钉在视口顶 y=10。
    fn sticky_parent_scene(scroll_top: f32) -> crate::scene::SceneNode {
        fn div(
            id: &str,
            nid: u64,
            props: Vec<(&str, String)>,
            children: Vec<crate::scene::SceneNode>,
        ) -> crate::scene::SceneNode {
            crate::scene::SceneNode {
                typ: NodeType::Div,
                kind: "div".into(),
                id: id.into(),
                nid,
                text: String::new(),
                props: props.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                events: vec![],
                children,
            }
        }
        let sticky = div(
            "sticky",
            3002,
            vec![
                ("width", "100".into()),
                ("height", "20".into()),
                ("position", "sticky".into()),
                ("top", "10".into()),
                ("bg", "#ff0000".into()),
            ],
            vec![],
        );
        let wrapper = div(
            "wrapper",
            3001,
            vec![("width", "100".into()), ("height", "40".into())],
            vec![
                div("lead", 3003, vec![("width", "100".into()), ("height", "20".into())], vec![]),
                sticky,
            ],
        );
        let filler = div(
            "filler",
            3004,
            vec![("width", "100".into()), ("height", "160".into())],
            vec![],
        );
        div(
            "vp",
            3000,
            vec![
                ("width", "100".into()),
                ("height", "60".into()),
                ("overflow", "scroll".into()),
                ("scroll-top", format!("{}", scroll_top)),
            ],
            vec![wrapper, filler],
        )
    }

    #[test]
    fn from_scene_sticky_constrained_by_parent_block() {
        let dl = DisplayList::from_scene(
            &sticky_parent_scene(40.0),
            800.0,
            600.0,
            &mut crate::layout::LayoutCache::new(),
        );
        let shapes: Vec<&ShapeDraw> = dl
            .shapes
            .iter()
            .filter(|s| s.bg_present && s.bg == (255, 0, 0))
            .collect();
        assert_eq!(shapes.len(), 1, "应只有一个红色 sticky shape");
        assert!(
            (shapes[0].y - (-20.0)).abs() < 1.0,
            "sticky 应随父块离开视口 y≈-20, got {}",
            shapes[0].y
        );
    }
}

#[cfg(test)]
mod background_tests {
    use super::*;
    use crate::binprotocol::NodeType;

    const RED_PNG: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGP4z8DwH4QZYAwAR8oH+WdZbrcAAAAASUVORK5CYII=";

    fn bg_scene() -> crate::scene::SceneNode {
        crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "bg".into(),
            nid: 4001,
            text: String::new(),
            props: [
                ("width".to_string(), "200".to_string()),
                ("height".to_string(), "100".to_string()),
                ("background-image".to_string(), format!("url({})", RED_PNG)),
                ("background-size".to_string(), "cover".to_string()),
                ("background-position".to_string(), "center".to_string()),
                ("background-repeat".to_string(), "no-repeat".to_string()),
            ].into_iter().collect(),
            events: vec![],
            children: vec![],
        }
    }

    #[test]
    fn from_scene_decodes_background_image() {
        let dl = DisplayList::from_scene(
            &bg_scene(), 800.0, 600.0, &mut crate::layout::LayoutCache::new(),
        );
        assert_eq!(dl.shapes.len(), 1, "应生成一个 shape");
        let bg = &dl.shapes[0].bg_image;
        assert!(bg.is_some(), "应解码出背景图");
        let (_, sz, pos, rep) = bg.as_ref().unwrap();
        assert_eq!(*sz, crate::background::BgSize { kind: crate::background::BgSizeKind::Cover, w: 0.0, h: 0.0 });
        assert_eq!(pos.x.v, 0.5, "center → 50%");
        assert_eq!(*rep, crate::background::BgRepeat::None);
    }

    #[test]
    fn from_scene_svg_background_image_decodes() {
        // SVG data URI 作为 background-image 必须能解码（与 <img src=SVG> 同路径）。
        // 回归：曾误以为 SVG background-image 不渲染，此处固定「解码链路」契约。
        const SVG: &str = "data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSIxMDAiIGhlaWdodD0iMTAwIiB2aWV3Qm94PSIwIDAgMTAwIDEwMCI+PGNpcmNsZSBjeD0iNTAiIGN5PSI1MCIgcj0iNDAiIGZpbGw9Im5vbmUiIHN0cm9rZT0iIzBhODRmZiIgc3Ryb2tlLXdpZHRoPSIxMCIvPjwvc3ZnPg==";
        let mut scene = bg_scene();
        scene.props.insert("background-image".into(), format!("url({})", SVG));
        let dl = DisplayList::from_scene(
            &scene, 800.0, 600.0, &mut crate::layout::LayoutCache::new(),
        );
        let bg = &dl.shapes[0].bg_image;
        assert!(bg.is_some(), "SVG background-image 应解码出背景图");
    }

    #[test]
    fn from_scene_bad_src_has_no_background() {
        let mut scene = bg_scene();
        scene.props.insert("background-image".into(), "data:image/png;base64,bm90LWFuLWltYWdl".into());
        let dl = DisplayList::from_scene(
            &scene, 800.0, 600.0, &mut crate::layout::LayoutCache::new(),
        );
        assert!(dl.shapes[0].bg_image.is_none(), "坏 src 不应有背景图");
    }

    /// 端到端：SVG img 节点（带 onClick）栅格化后登记 ID 拾取区，
    /// hit_svg 用 object-fit 逆映射读 ID 图像素，命中曲线/重叠/环线并反查 data-path-id；
    /// 环心/背景穿透返回 None。
    #[test]
    fn svg_img_hit_uses_id_buffer_and_object_fit_inverse() {
        use crate::binprotocol::NodeType;
        const SVG_B64: &str = "PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHdpZHRoPSI0ODAiIGhlaWdodD0iMzIwIiB2aWV3Qm94PSIwIDAgNDgwIDMyMCI+PHJlY3QgaWQ9ImJnIiB4PSIwIiB5PSIwIiB3aWR0aD0iNDgwIiBoZWlnaHQ9IjMyMCIgZmlsbD0iIzEwMTAxOCIvPjxwYXRoIGlkPSJibG9iLWEiIGQ9Ik0gMzAgNjAgQyAxMDAgMjAsIDE5MCA0MCwgMTgwIDEyMCBDIDE3MCAyMDAsIDEwMCAyMjAsIDU1IDE5MCBDIDE1IDE2MCwgMTUgMTEwLCAzMCA2MCBaIiBmaWxsPSIjZTU4NTNmIi8+PHBhdGggaWQ9ImJsb2ItYiIgZD0iTSAxNjAgMTAwIEMgMjUwIDcwLCAzNDAgMTEwLCAzMzAgMTkwIEMgMzIwIDI2MCwgMjQwIDI3MCwgMTkwIDIzMCBDIDE1MCAxOTUsIDE0MCAxMzAsIDE2MCAxMDAgWiIgZmlsbD0iIzNkOGJmZCIvPjxwYXRoIGlkPSJyaW5nLWMiIGQ9Ik0gNDAwIDE2MCBtIC00NSAwIGEgNDUgNDUgMCAxIDAgOTAgMCBhIDQ1IDQ1IDAgMSAwIC05MCAwIiBmaWxsPSJub25lIiBzdHJva2U9IiNmZmQyM2YiIHN0cm9rZS13aWR0aD0iMTQiLz48L3N2Zz4=";
        let svg_src = format!("data:image/svg+xml;base64,{}", SVG_B64);
        let root = crate::scene::SceneNode {
            typ: NodeType::Div, kind: "div".into(), id: String::new(), nid: 1,
            text: String::new(), props: Default::default(), events: vec![],
            children: vec![crate::scene::SceneNode {
                typ: NodeType::Div, kind: "img".into(), id: String::new(), nid: 2,
                text: String::new(),
                props: [
                    ("src".to_string(), svg_src),
                    ("width".to_string(), "480".into()),
                    ("height".to_string(), "320".into()),
                    ("object-fit".to_string(), "fill".into()),
                ].into_iter().collect(),
                events: vec!["onClick".into()], children: vec![],
            }],
        };
        let dl = DisplayList::from_scene(&root, 480.0, 320.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.svg_hits.len(), 1, "应登记 1 个 SVG 拾取区");
        // object-fit=fill：逻辑坐标即 SVG 局部坐标。
        let at = |x, y| dl.hit_svg(x, y).map(|(nid, _eid, label)| (nid, label));
        assert_eq!(at(80.0, 120.0), Some((2, "blob-a".into())));
        assert_eq!(at(260.0, 170.0), Some((2, "blob-b".into())));
        assert_eq!(at(172.0, 150.0), Some((2, "blob-b".into())), "重叠区命中 z 序上层");
        assert_eq!(at(400.0, 115.0), Some((2, "ring-c".into())), "stroke-only 命中");
        assert_eq!(at(400.0, 160.0), None, "环心空洞穿透");
        assert_eq!(at(460.0, 30.0), None, "背景穿透");
    }
}

#[cfg(test)]
mod abs_text_tests {
    use super::*;
    use crate::binprotocol::NodeType;

    fn node(
        typ: NodeType,
        id: &str,
        nid: u64,
        text: &str,
        props: Vec<(&str, &str)>,
        children: Vec<crate::scene::SceneNode>,
    ) -> crate::scene::SceneNode {
        crate::scene::SceneNode {
            typ,
            kind: if typ == NodeType::Text { "#text".into() } else { "div".into() },
            id: id.into(),
            nid,
            text: text.into(),
            props: props
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            events: vec![],
            children,
        }
    }

    /// 胶囊：relative 120x40、overflow:hidden；内部一个文字节点。
    /// 胶囊在根 (0,0)，clip 应为 (0,0,120,40)。
    fn capsule_with_text(text_extra: Vec<(&str, &str)>) -> crate::scene::SceneNode {
        let mut tp: Vec<(&str, &str)> =
            vec![("font-size", "16"), ("color", "#ffffff")];
        tp.extend(text_extra);
        let t = node(NodeType::Text, "captext", 3, "胶囊文字", tp, vec![]);
        node(
            NodeType::Div,
            "capsule",
            2,
            "",
            vec![
                ("width", "120"),
                ("height", "40"),
                ("overflow", "hidden"),
                ("bg", "#ff0000"),
            ],
            vec![t],
        )
    }

    fn run(root: crate::scene::SceneNode) -> DisplayList {
        DisplayList::from_scene(&root, 800.0, 600.0, &mut crate::layout::LayoutCache::new())
    }

    fn find_text(dl: &DisplayList) -> &TextDraw {
        dl.texts
            .iter()
            .find(|t| t.text.contains("胶囊文字"))
            .expect("胶囊文字应进入绘制指令（背景画出但文字丢失=旧 bug）")
    }

    /// 文字节点自身 position:absolute + left/top 必须生效：
    /// 过去 build() 的 Text 分支用默认 Style（Relative），inset 全被忽略，
    /// 文字落在父容器 flex 流原点 (0,0) 而非 (30,10)。
    #[test]
    fn abs_text_honors_left_top() {
        let root = node(
            NodeType::Div,
            "root",
            1,
            "",
            vec![("width", "800"), ("height", "600")],
            vec![capsule_with_text(vec![("position", "absolute"), ("left", "30"), ("top", "10")])],
        );
        let dl = run(root);
        let t = find_text(&dl);
        assert!(
            (t.x - 30.0).abs() < 1.0,
            "absolute left=30 应生效, got x={}",
            t.x
        );
        assert!(
            (t.y - 10.0).abs() < 1.0,
            "absolute top=10 应生效, got y={}",
            t.y
        );
    }

    /// right/bottom inset 同样必须生效（CSS 绝对定位语义）。
    #[test]
    fn abs_text_honors_right_bottom() {
        let root = node(
            NodeType::Div,
            "root",
            1,
            "",
            vec![("width", "800"), ("height", "600")],
            vec![capsule_with_text(vec![("position", "absolute"), ("right", "10"), ("bottom", "5")])],
        );
        let dl = run(root);
        let t = find_text(&dl);
        let tw = crate::wrap::text_width(&t.text, 16.0);
        let expected_x = 120.0 - 10.0 - tw;
        let expected_y = 40.0 - 5.0 - 16.0 * 1.35;
        assert!(
            (t.x - expected_x).abs() < 2.0,
            "absolute right=10 应生效, got x={} expected={}",
            t.x,
            expected_x
        );
        assert!(
            (t.y - expected_y).abs() < 2.0,
            "absolute bottom=5 应生效, got y={} expected={}",
            t.y,
            expected_y
        );
    }

    /// absolute 文字在 overflow:hidden 容器内的 clip 必须仍是容器矩形
    /// （glyphon TextBounds 回归背景：坐标系错导致文字被整段剔除变空白）。
    #[test]
    fn abs_text_in_overflow_capsule_keeps_clip() {
        let root = node(
            NodeType::Div,
            "root",
            1,
            "",
            vec![("width", "800"), ("height", "600")],
            vec![capsule_with_text(vec![("position", "absolute"), ("left", "30"), ("top", "10")])],
        );
        let dl = run(root);
        let t = find_text(&dl);
        let clip = t.clip.expect("overflow 容器内文字应有 clip");
        assert!(
            (clip.0 - 0.0).abs() < 0.5
                && (clip.1 - 0.0).abs() < 0.5
                && (clip.2 - 120.0).abs() < 0.5
                && (clip.3 - 40.0).abs() < 0.5,
            "clip 应为胶囊矩形 (0,0,120,40), got {:?}",
            clip
        );
    }

    /// 复现 design.md 记录的历史 bug：column flex 舞台里的 position:absolute
    /// 浮层必须相对容器定位（top=20 贴容器顶部），不得被 flex 流/居中推到中部。
    #[test]
    fn abs_child_in_flex_container_anchors_to_container() {
        let stage = node(
            NodeType::Div,
            "stage",
            1,
            "",
            vec![
                ("width", "100%"),
                ("height", "100%"),
                ("flex-direction", "column"),
            ],
            vec![
                node(NodeType::Div, "info", 2, "", vec![("height", "60"), ("bg", "#111111")], vec![]),
                node(NodeType::Div, "video", 3, "", vec![("flex", "1"), ("bg", "#222222")], vec![]),
                node(NodeType::Div, "ctrl", 4, "", vec![("height", "80"), ("bg", "#333333")], vec![]),
                node(
                    NodeType::Div,
                    "title",
                    5,
                    "",
                    vec![
                        ("position", "absolute"),
                        ("top", "20"),
                        ("left", "20"),
                        ("width", "200"),
                        ("height", "30"),
                        ("bg", "#00ff00"),
                    ],
                    vec![],
                ),
            ],
        );
        let dl = run(stage);
        let s = dl
            .shapes
            .iter()
            .find(|s| s.bg_present && s.bg == (0, 255, 0))
            .expect("abs 浮层 shape 应存在");
        assert!(
            (s.x - 20.0).abs() < 1.0,
            "abs left=20 应相对容器, got x={}",
            s.x
        );
        assert!(
            (s.y - 20.0).abs() < 1.0,
            "abs top=20 应贴容器顶部(而非 flex 中部), got y={}",
            s.y
        );
    }

    /// 稳定态证明：flex 容器里带 inset 的 abs 浮层，无论布局重建帧还是
    /// 缓存复用帧（只改纯绘制属性），坐标都必须精确一致——这是影院舞台
    /// 「控制条贴底、片名贴顶」改用 position:absolute 浮层的前提。
    #[test]
    fn abs_in_flex_stays_stable_across_cached_frames() {
        fn stage(title_bg: &str) -> crate::scene::SceneNode {
            node(
                NodeType::Div, "root", 1, "", vec![("width", "800"), ("height", "600")], vec![
                    node(NodeType::Div, "stage", 2, "", vec![
                        ("width", "100%"), ("height", "100%"), ("flex-direction", "column"),
                    ], vec![
                        // 画面区：flex:1 + 居中，与影院舞台一致
                        node(NodeType::Div, "video", 3, "", vec![
                            ("flex", "1"), ("bg", "#222222"), ("justify-content", "center"), ("align-items", "center"),
                        ], vec![]),
                        // 片名浮层：top=0 left=0 贴顶，显式 inset
                        node(NodeType::Div, "title", 4, "", vec![
                            ("position", "absolute"), ("top", "0"), ("left", "0"),
                            ("width", "200"), ("height", "30"), ("bg", title_bg),
                        ], vec![]),
                        // 控制条浮层：bottom=0 left=0 贴底，显式 inset
                        node(NodeType::Div, "ctrl", 5, "", vec![
                            ("position", "absolute"), ("bottom", "0"), ("left", "0"),
                            ("width", "800"), ("height", "80"), ("bg", "#00ff00"),
                        ], vec![]),
                    ]),
                ],
            )
        }

        let mut cache = crate::layout::LayoutCache::new();
        // 帧 1：重建
        let a = DisplayList::from_scene(&stage("#ff0000"), 800.0, 600.0, &mut cache);
        // 帧 2：只改片名 bg（纯绘制属性）→ 布局复用路径
        let b = DisplayList::from_scene(&stage("#0000ff"), 800.0, 600.0, &mut cache);
        assert_eq!(cache.rebuilds, 1, "纯 bg 变化不得重建布局");
        assert!(cache.reuses >= 1, "第二帧应命中布局复用");

        for (label, dl) in [("重建帧", &a), ("复用帧", &b)] {
            let title = dl.shapes.iter()
                .find(|s| s.bg_present && (s.bg == (255, 0, 0) || s.bg == (0, 0, 255)))
                .expect("片名浮层 shape 应存在");
            let ctrl = dl.shapes.iter()
                .find(|s| s.bg_present && s.bg == (0, 255, 0))
                .expect("控制条浮层 shape 应存在");
            assert!((title.x - 0.0).abs() < 0.5 && (title.y - 0.0).abs() < 0.5,
                "{} 片名应贴容器左上 (0,0), got ({},{})", label, title.x, title.y);
            assert!((ctrl.x - 0.0).abs() < 0.5 && (ctrl.y - 520.0).abs() < 0.5,
                "{} 控制条应贴容器底 (0,520), got ({},{})", label, ctrl.x, ctrl.y);
        }
    }

    /// 回归：还原 main.gx 影院舞台——三个浮层靠 inset stretch + width=auto 定位
    /// （画面区四边=0 撑满；信息条 top/left/right=0；控制条 bottom/left/right=0）。
    /// 现有 abs 测试用的是显式宽高 + 部分 inset，未覆盖此路径；这里锁定 Taffy 对
    /// 「abs + 四边 inset=0」「abs + left/right=0 无 width」的 stretch 语义与 CSS 一致。
    #[test]
    fn abs_inset_stretch_fills_and_anchors() {
        let root = node(
            NodeType::Div, "root", 1, "",
            vec![("width", "100%"), ("height", "100%")],
            vec![
                // 画面区：四边 inset=0，无 width/height → 撑满 800x600
                node(NodeType::Div, "viewport", 10, "", vec![
                    ("position", "absolute"), ("top", "0"), ("right", "0"),
                    ("bottom", "0"), ("left", "0"), ("bg", "#111111"),
                ], vec![]),
                // 信息条：top/left/right=0，无 width/bottom → x=0/w=800 贴顶
                node(NodeType::Div, "info", 11, "", vec![
                    ("position", "absolute"), ("top", "0"), ("left", "0"), ("right", "0"),
                    ("padding", "16 20"), ("bg", "#222222"),
                ], vec![
                    node(NodeType::Text, "ttl", 12, "片名", vec![("font-size", "26"), ("color", "#ffffff")], vec![]),
                ]),
                // 控制条：bottom/left/right=0，无 width/top → x=0/w=800 贴底
                node(NodeType::Div, "ctrl", 13, "", vec![
                    ("position", "absolute"), ("bottom", "0"), ("left", "0"), ("right", "0"),
                    ("padding", "12 20 16"), ("bg", "#333333"),
                ], vec![
                    node(NodeType::Text, "ctl", 14, "播放", vec![("font-size", "11"), ("color", "#ffffff")], vec![]),
                ]),
            ],
        );
        let dl = run(root);
        let by_bg = |bg: (u8, u8, u8)| {
            dl.shapes.iter().find(|s| s.bg_present && s.bg == bg)
                .expect("浮层 shape 应存在").clone()
        };
        let vp = by_bg((17, 17, 17));
        assert!((vp.x).abs() < 0.5 && (vp.y).abs() < 0.5
            && (vp.w - 800.0).abs() < 0.5 && (vp.h - 600.0).abs() < 0.5,
            "画面区四边 inset=0 应撑满 (0,0,800,600), got ({},{},{},{})", vp.x, vp.y, vp.w, vp.h);
        let info = by_bg((34, 34, 34));
        assert!((info.x).abs() < 0.5 && (info.y).abs() < 0.5 && (info.w - 800.0).abs() < 0.5,
            "信息条 top/left/right=0 应贴顶且横向撑满, got ({},{},{},{})", info.x, info.y, info.w, info.h);
        let ctrl = by_bg((51, 51, 51));
        assert!((ctrl.x).abs() < 0.5 && (ctrl.w - 800.0).abs() < 0.5
            && ((ctrl.y + ctrl.h) - 600.0).abs() < 0.5,
            "控制条 bottom/left/right=0 应贴底且横向撑满, got ({},{},{},{})", ctrl.x, ctrl.y, ctrl.w, ctrl.h);
    }
}

#[cfg(test)]
mod wrap_integration_tests {
    use super::DisplayList;
    use crate::binprotocol::NodeType;
    use crate::scene::SceneNode;
    use std::collections::HashMap;

    /// 构造 Issue 2 的 counter 场景：column + align-items:center + 容器，内含
    /// 单行文本 "GoX Counter"@18（估算宽 110.88）。
    fn counter_scene(extra: Vec<(&str, &str)>) -> SceneNode {
        let mut pp: HashMap<String, String> =
            [("flex-direction", "column"), ("align-items", "center")]
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect();
        for (k, v) in extra {
            pp.insert(k.into(), v.into());
        }
        let tp: HashMap<String, String> = [("color", "#38bdf8"), ("font-size", "18")]
            .into_iter()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "root".into(),
            nid: 1,
            text: String::new(),
            props: pp,
            events: vec![],
            children: vec![SceneNode {
                typ: NodeType::Text,
                kind: "text".into(),
                id: "title".into(),
                nid: 2,
                text: "GoX Counter".into(),
                props: tp,
                events: vec![],
                children: vec![],
            }],
        }
    }

    fn emitted_title(sc: &SceneNode) -> String {
        let dl = DisplayList::from_scene(sc, 520.0, 640.0, &mut crate::layout::LayoutCache::new());
        assert_eq!(dl.texts.len(), 1, "应有且仅有一条文本绘制指令");
        dl.texts[0].text.clone()
    }

    /// Issue 2 回归：标题文本在足够宽/紧凑容器下都完整可见（单行、无裁剪）。
    /// 修复前绘制端拿自身盒宽重折，盒宽与估算宽差 0.88px 即折成 2 行，
    /// 第二行落在 1 行高度之外被裁剪 → 文本消失；修复后复用 measure 的
    /// 单行折行结果，恒定可见。
    #[test]
    fn counter_title_stays_single_line_and_visible() {
        // 容器足够宽。
        assert_eq!(
            emitted_title(&counter_scene(vec![("height", "28")])),
            "GoX Counter"
        );
        // 容器 width:111（估算宽 110.88，刚好装得下）——issue 变体 G。
        assert_eq!(
            emitted_title(&counter_scene(vec![("width", "111"), ("height", "28")])),
            "GoX Counter"
        );
        // 容器 width:464（很宽）——issue 变体 F，修复前同样空白。
        assert_eq!(
            emitted_title(&counter_scene(vec![("width", "464"), ("height", "28")])),
            "GoX Counter"
        );
    }

    /// nowrap（pre）场景：文本保持单行，且不被错误重折。
    #[test]
    fn counter_title_nowrap_stays_visible() {
        let sc = counter_scene(vec![("height", "28")]);
        // 在文本节点上加 white-space:pre。
        let mut root = sc;
        root.children[0]
            .props
            .insert("white-space".into(), "pre".into());
        assert_eq!(emitted_title(&root), "GoX Counter");
    }

    /// 真正需要折行的窄盒场景：应折行且不得丢字符（证明修复没有把折行一刀切掉）。
    #[test]
    fn narrow_box_still_wraps_without_losing_chars() {
        let sc = counter_scene(vec![("width", "70"), ("height", "60")]);
        let text = emitted_title(&sc);
        let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            compact, "GoXCounter",
            "折行文本不得丢字符（行尾空格按 CSS 折叠）"
        );
        assert!(text.contains('\n'), "窄盒应折行");
    }
}


// ---------- 滚动帧 emit 缓存复用回归测试 ----------
#[cfg(test)]
mod scroll_emit_cache_tests {
    use super::*;
    use crate::scene::SceneNode;
    use crate::binprotocol::NodeType;

    fn grid(scroll_top: f32) -> SceneNode {
        let mut kids = Vec::new();
        for i in 0..8 {
            kids.push(SceneNode {
                typ: NodeType::Div,
                kind: "div".into(),
                id: format!("ep{}", i),
                nid: 2000 + i as u64,
                text: format!("第{}集", i + 1),
                props: [
                    ("height".to_string(), "34".to_string()),
                    ("width".to_string(), "60".to_string()),
                ].into_iter().collect(),
                events: vec![],
                children: vec![],
            });
        }
        SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "grid".into(),
            nid: 1999,
            text: String::new(),
            props: [
                ("width".to_string(), "340".to_string()),
                ("height".to_string(), "120".to_string()),
                ("overflow".to_string(), "auto".to_string()),
                ("flex-direction".to_string(), "row".to_string()),
                ("flex-wrap".to_string(), "wrap".to_string()),
                ("gap".to_string(), "6".to_string()),
                ("scroll-top".to_string(), format!("{}", scroll_top)),
            ].into_iter().collect(),
            events: vec![],
            children: kids,
        }
    }

    /// 真实 vidpeek 剧集区结构：overflow:auto 视口 + flex-wrap + 131×(div>span)。
    /// 回归点：纯滚动帧必须跨帧复用 emit 签名表——否则每帧对 262 节点重算
    /// render_sig（实测占滚动帧 69% 耗时），131 集剧集区滚动"一卡一卡"。
    /// 判据：滚动帧的签名表被复用——scroll 容器强制 miss 后，flex-wrap 子树整段
    /// 命中平移（段级复用，131 chip 不逐个 emit），miss 增量远小于 262；同时首行
    /// 文本随 scroll 精确平移、布局不重建。
    #[test]
    fn nested_131_scroll_reuses_sig_table_and_shifts() {
        const NCHIPS: usize = 131;
        let build = |top: f32| {
            let mut chips = Vec::new();
            for i in 0..NCHIPS {
                chips.push(SceneNode {
                    typ: NodeType::Div, kind: "div".into(), id: format!("w{}", i),
                    nid: 3000 + i as u64 * 2, text: String::new(),
                    props: [("width".to_string(), "18%".to_string()), ("height".to_string(), "30".to_string())].into_iter().collect(),
                    events: vec![],
                    children: vec![SceneNode {
                        typ: NodeType::Text, kind: "span".into(), id: format!("s{}", i),
                        nid: 3001 + i as u64 * 2, text: format!("{}", i+1),
                        props: [("font-size".to_string(), "11".to_string())].into_iter().collect(),
                        events: vec![], children: vec![],
                    }],
                });
            }
            let wrap = SceneNode {
                typ: NodeType::Div, kind: "div".into(), id: "wrap".into(), nid: 2999,
                text: String::new(),
                props: [("flex-direction".to_string(),"row".into()),("flex-wrap".into(),"wrap".into()),("gap".into(),"6".into()),("width".into(),"100%".into())].into_iter().collect(),
                events: vec![], children: chips,
            };
            SceneNode {
                typ: NodeType::Div, kind: "div".into(), id: "vp".into(), nid: 2998,
                text: String::new(),
                props: [("width".to_string(),"340".into()),("height".to_string(),"260".into()),
                        ("overflow".to_string(),"auto".into()),("padding".into(),"6".into()),
                        ("scroll-top".to_string(),format!("{}",top))].into_iter().collect(),
                events: vec![], children: vec![wrap],
            }
        };
        let mut cache = crate::layout::LayoutCache::new();
        let base = DisplayList::from_scene(&build(0.0), 360.0, 780.0, &mut cache);
        let _ = DisplayList::from_scene(&build(1.0), 360.0, 780.0, &mut cache);
        // 滚动帧：签名表复用，scroll 容器强制 miss（1），flex-wrap 子树整段命中
        // 平移（1）——段级复用意味着 131 个 chip 不逐个 emit，miss 增量应极小。
        let h0 = cache.emit.hits;
        let m0 = cache.emit.misses;
        let scrolled = DisplayList::from_scene(&build(41.0), 360.0, 780.0, &mut cache);
        let hit_gain = cache.emit.hits - h0;
        let miss_gain = cache.emit.misses - m0;
        assert!(
            hit_gain >= 1,
            "签名表复用帧应命中 flex-wrap 整段，实际 hit_gain={}",
            hit_gain
        );
        assert!(
            miss_gain <= 4,
            "签名表复用帧只应 scroll 容器 miss（段级复用），实际 miss_gain={}（全量 emit 会 >262）",
            miss_gain
        );
        // 首行文本 y 随 scroll 精确上移 41px（0→41），验证段平移坐标正确。
        let t0 = base.texts.iter().find(|t| t.text == "1").map(|t| t.y);
        let t1 = scrolled.texts.iter().find(|t| t.text == "1").map(|t| t.y);
        if let (Some(a), Some(b)) = (t0, t1) {
            assert!(
                (a - b - 41.0).abs() < 0.6,
                "滚动 41px 后首行文本 y 应从 {:.1} 到 {:.1}，实际 {:.1}",
                a, a - 41.0, b
            );
        }
        // 连续滚动多帧：布局不得重建，签名表持续复用。
        let rebuilt0 = cache.rebuilds;
        for f in 0..20 {
            let _ = DisplayList::from_scene(&build(41.0 + f as f32 * 8.0), 360.0, 780.0, &mut cache);
        }
        assert_eq!(cache.rebuilds, rebuilt0, "纯滚动不得重建布局");
    }

    /// 回归：滚到底越界饱和（scroll-top 远超 max）后回弹到 max，再反向滚——
    /// 剧集内容不得整屏空白。真实窗口观测：滚到底后 emit 缓存槽在越界态
    /// (scroll-top≈804, max=712) 建立，回弹到 712 再反向到 672 时内容空白。
    /// 判据：视口 [0,260] 内应有相当数量的剧集文本。
    #[test]
    fn overscroll_then_reverse_keeps_content_visible() {
        const NCHIPS: usize = 131;
        let build = |top: f32| {
            let mut chips = Vec::new();
            for i in 0..NCHIPS {
                chips.push(SceneNode {
                    typ: NodeType::Div, kind: "div".into(), id: format!("w{}", i),
                    nid: 3000 + i as u64 * 2, text: String::new(),
                    props: [("width".to_string(), "18%".to_string()), ("height".to_string(), "30".to_string())].into_iter().collect(),
                    events: vec![],
                    children: vec![SceneNode {
                        typ: NodeType::Text, kind: "span".into(), id: format!("s{}", i),
                        nid: 3001 + i as u64 * 2, text: format!("{}", i+1),
                        props: [("font-size".to_string(), "11".to_string())].into_iter().collect(),
                        events: vec![], children: vec![],
                    }],
                });
            }
            let wrap = SceneNode {
                typ: NodeType::Div, kind: "div".into(), id: "wrap".into(), nid: 2999,
                text: String::new(),
                props: [("flex-direction".to_string(),"row".into()),("flex-wrap".into(),"wrap".into()),("gap".into(),"6".into()),("width".into(),"100%".into())].into_iter().collect(),
                events: vec![], children: chips,
            };
            SceneNode {
                typ: NodeType::Div, kind: "div".into(), id: "vp".into(), nid: 2998,
                text: String::new(),
                props: [("width".to_string(),"340".into()),("height".to_string(),"260".into()),
                        ("overflow".to_string(),"auto".into()),("padding".into(),"6".into()),
                        ("scroll-top".to_string(),format!("{}",top))].into_iter().collect(),
                events: vec![], children: vec![wrap],
            }
        };
        let visible = |dl: &DisplayList| -> usize {
            dl.texts.iter().filter(|t| {
                let n = t.text.parse::<u32>().ok();
                n.is_some() && t.y >= -2.0 && t.y <= 260.0
            }).count()
        };
        let mut cache = crate::layout::LayoutCache::new();
        let _ = DisplayList::from_scene(&build(0.0), 360.0, 780.0, &mut cache);
        // 逐帧滚到底（含越界饱和 804）
        for top in [40.0, 100.0, 200.0, 400.0, 650.0, 712.0, 780.0, 804.0, 804.0, 804.0] {
            let _ = DisplayList::from_scene(&build(top), 360.0, 780.0, &mut cache);
        }
        // 回弹到 max
        let rebound = DisplayList::from_scene(&build(712.0), 360.0, 780.0, &mut cache);
        let n_rebound = visible(&rebound);
        // 反向滚
        let rev = DisplayList::from_scene(&build(672.0), 360.0, 780.0, &mut cache);
        let n_rev = visible(&rev);
        eprintln!("[DBG] visible texts: rebound(712)={} reverse(672)={}", n_rebound, n_rev);
        assert!(n_rebound > 3, "回弹到底视口内应有多集文本，实际 {}", n_rebound);
        assert!(n_rev > 3, "反向滚后视口内应有多集文本（不得空白），实际 {}", n_rev);
    }

    #[test]
    fn scroll_hits_cache_and_shifts_coords() {
        let mut cache = crate::layout::LayoutCache::new();
        let frame0 = DisplayList::from_scene(&grid(0.0), 360.0, 780.0, &mut cache);
        let hits0 = cache.emit.hits;
        assert!(hits0 < 20, "首帧应基本全 miss（无缓存）");
        // 记录首帧第一个按钮 shape 的 y
        let y0 = frame0.shapes.iter().find(|s| s.y > 0.0).map(|s| s.y).unwrap_or(0.0);

        // 第2帧（scroll=10）：布局命中、emit 首次存槽
        let _frame1 = DisplayList::from_scene(&grid(10.0), 360.0, 780.0, &mut cache);
        // 第3帧（scroll=20）：应命中第2帧的槽
        let hits_before = cache.emit.hits;
        let frame1 = DisplayList::from_scene(&grid(20.0), 360.0, 780.0, &mut cache);
        let hits_gain = cache.emit.hits - hits_before;
        assert!(hits_gain > 0, "滚动帧应命中 emit 缓存，实际新增命中={}", hits_gain);

        // 滚动 20px：同一图元 y 应恰好 -20（平移正确）
        let y1 = frame1.shapes.iter().find(|s| s.y > -100.0 && s.y < 200.0).map(|s| s.y);
        // 用文本 y 校验更稳：第1集文本
        let t0 = frame0.texts.iter().find(|t| t.text.starts_with("第1集")).map(|t| t.y);
        let t1 = frame1.texts.iter().find(|t| t.text.starts_with("第1集")).map(|t| t.y);
        if let (Some(a), Some(b)) = (t0, t1) {
            assert!((a - b - 20.0).abs() < 0.5,
                "滚动 20px 后文本 y 应从 {:.1} 变为 {:.1}，实际 {:.1}（平移错误可能漏字段）", a, a - 20.0, b);
        }
        let _ = (y0, y1);
    }
}

