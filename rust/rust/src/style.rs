//! 样式解析与动画插值。语义与 Skia 后端 backend/skia/style.go 完全对齐：
//! host 只透传 Props 字符串，后端在此解释 position/overflow/transform/transition/shadow。
//! 所有解析失败静默回退默认值，后端永不因脏 props 崩溃。

use crate::scene::SceneNode;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Position {
    Relative,
    Absolute,
    /// 参与 flex 流，滚动时相对最近 overflow 祖先吸附到 inset 指定的边缘。
    Sticky,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Overflow {
    Visible,
    Hidden,
    Scroll,
    Auto,
    /// CSS `overflow:clip`：裁剪内容但不创建滚动容器（不可滚动、无滚动条）。
    Clip,
}

impl Overflow {
    /// 该轴是否产生裁剪（CSS：visible 不裁剪，其余均裁剪，含 clip）。
    pub fn clips_any(self) -> bool {
        !matches!(self, Overflow::Visible)
    }

    /// 是否为滚动容器：scroll/auto/hidden 允许滚动（hidden 仅脚本滚动），
    /// clip 与 visible 都不是滚动容器——不响应 scroll-top。
    pub fn scrollable(self) -> bool {
        matches!(self, Overflow::Scroll | Overflow::Auto | Overflow::Hidden)
    }

    /// 是否绘制滚动条：只有 scroll/auto 画出可见滚动条。
    /// CSS 规范里 overflow:hidden 裁剪内容、用户不可滚动、也不显示滚动条
    /// （仅脚本可通过 scrollTop 滚动）；clip 同样不画。
    /// 注意与 scrollable() 区分——hidden 是滚动容器（脚本可滚）但绝不画滚动条。
    /// 绘制端必须用本方法，不能用 scrollable()，否则 hidden 容器内容超高时
    /// 会画出一根「滚轮却滚不动」的死滚动条（实测 vidpeek 右栏双滚动条）。
    pub fn shows_scrollbar(self) -> bool {
        matches!(self, Overflow::Scroll | Overflow::Auto)
    }
}

/// 合并 overflow-x / overflow-y 与 shorthand 为单一有效裁剪值。
///
/// CSS 规范：若一轴为 visible 而另一轴非 visible，则 visible 计算为 auto——
/// 因此只要任一轴裁剪，整体即裁剪（取第一个非 visible 的轴值）。Rust 绘制端
/// 用单一矩形 scissor 裁剪，两轴裁剪与单轴裁剪在视觉上同为"裁到容器矩形"，
/// 故合并为单一 Overflow 即可对齐浏览器的裁剪效果。
fn merge_overflow(x: Overflow, y: Overflow) -> Overflow {
    match (x.clips_any(), y.clips_any()) {
        (false, false) => Overflow::Visible,
        (true, _) => x,
        (_, true) => y,
    }
}

/// 解析单个 overflow 值（shorthand 与 x/y 共用）。
fn parse_overflow_value(v: &str) -> Overflow {
    match v.trim().to_ascii_lowercase().as_str() {
        "hidden" => Overflow::Hidden,
        "scroll" => Overflow::Scroll,
        "auto" => Overflow::Auto,
        "clip" => Overflow::Clip,
        _ => Overflow::Visible,
    }
}

/// 缓动函数。四档关键字走 Web 标准 cubic-bezier 曲线；自定义 cubic-bezier(x1,y1,x2,y2)
/// 与 CSS 语义一致（控制点 x 限 0..=1，y 不限，与浏览器一致）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Easing {
    Linear,
    Ease,
    EaseIn,
    EaseOut,
    EaseInOut,
    CubicBezier(f32, f32, f32, f32),
}

impl Easing {
    /// 展开为 cubic-bezier 的四个控制点（CSS 标准值）。
    fn points(self) -> (f32, f32, f32, f32) {
        match self {
            Easing::Linear => (0.0, 0.0, 1.0, 1.0),
            Easing::Ease => (0.25, 0.1, 0.25, 1.0),
            Easing::EaseIn => (0.42, 0.0, 1.0, 1.0),
            Easing::EaseOut => (0.0, 0.0, 0.58, 1.0),
            Easing::EaseInOut => (0.42, 0.0, 0.58, 1.0),
            Easing::CubicBezier(x1, y1, x2, y2) => (x1, y1, x2, y2),
        }
    }
}

#[derive(Clone, Debug)]
pub struct BoxShadow {
    pub offset_x: f32,
    pub offset_y: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: (u8, u8, u8, u8), // ARGB alpha
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub translate_x: f32,
    pub translate_y: f32,
    /// 等比因子（默认 1）。CSS scale(s)。
    pub scale: f32,
    /// RN 非等比分量（默认 1）。transform:[{scaleX:x},{scaleY:y}]。
    /// 最终水平/垂直缩放 = scale*scale_x / scale*scale_y。
    pub scale_x: f32,
    pub scale_y: f32,
    /// 旋转角度（度，顺时针）。RN transform: [{rotate:'180deg'}] 排序箭头翻转。
    pub rotate: f32,
}
impl Default for Transform {
    fn default() -> Self {
        Self {
            translate_x: 0.0,
            translate_y: 0.0,
            scale: 1.0,
            scale_x: 1.0,
            scale_y: 1.0,
            rotate: 0.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TransitionItem {
    pub property: String,
    pub duration: f32, // ms
    pub delay: f32,    // ms
    pub easing: Easing,
    /// spring 物理参数（Some 时忽略 duration/easing，走物理弹簧采样）。
    pub spring: Option<crate::spring::SpringSpec>,
}

/// 一帧解析出的样式。只保留与新增能力相关的字段；flex 仍由 Taffy 直接读 props。
#[derive(Clone, Debug)]
pub struct Style {
    pub opacity: f32,
    pub position: Position,
    pub inset: [f32; 4], // top,right,bottom,left；NaN = auto
    pub overflow: Overflow,
    pub scroll_top: f32,
    pub scroll_left: f32,
    pub transform: Transform,
    pub shadow: Option<BoxShadow>,
    pub transition: Vec<TransitionItem>,
    /// CSS 背景图链路（background-image/size/position/repeat）。
    pub bg_image: crate::background::BackgroundImage,
    /// 绘制层级（z-index）：不影响 Taffy 布局，emit 时按值稳定排序绘制/命中顺序。
    pub z_index: i32,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            opacity: 1.0,
            position: Position::Relative,
            inset: [f32::NAN; 4],
            overflow: Overflow::Visible,
            scroll_top: 0.0,
            scroll_left: 0.0,
            transform: Transform::default(),
            shadow: None,
            transition: vec![],
            bg_image: crate::background::BackgroundImage::default(),
            z_index: 0,
        }
    }
}

/// 声明式动画解析结果，语义与 Go 端 gxscene.AnimationSpec / AnimationStyle 对齐。
#[derive(Clone, Debug)]
pub struct AnimationSpec {
    pub duration_ms: i64,
    pub iterations: i64, // -1 = infinite
    /// 内嵌关键帧（自定义动画）；为空表示内置 blink 方波。
    pub keyframes: Vec<Keyframe>,
}

/// 单个关键帧：offset ∈ [0,1]，props 是该帧的样式覆盖。
#[derive(Clone, Debug)]
pub struct Keyframe {
    pub offset: f32,
    pub props: HashMap<String, String>,
}

impl AnimationSpec {
    /// 按绝对时钟 now_ms 采样 blink 的 opacity。返回 None 表示不覆盖基础 opacity。
    /// 相位 < 50% → 1.0，否则 0.0；有限次数结束后不覆盖（fill-mode:none）。
    pub fn sample_blink(&self, now_ms: i64) -> Option<f32> {
        if self.duration_ms <= 0 {
            return None;
        }
        if self.iterations > 0 && now_ms >= self.duration_ms * self.iterations {
            return None;
        }
        let phase = now_ms % self.duration_ms;
        Some(if phase * 2 < self.duration_ms {
            1.0
        } else {
            0.0
        })
    }

    /// 采样内嵌关键帧动画：按绝对时钟定位当前帧区间，逐属性插值。
    /// 返回 (属性名, 协议字符串) 列表供写回临时树；有限次数结束后返回空。
    pub fn sample_keyframes(&self, now_ms: i64) -> Vec<(String, String)> {
        if self.keyframes.is_empty() || self.duration_ms <= 0 {
            return Vec::new();
        }
        if self.iterations > 0 && now_ms >= self.duration_ms * self.iterations {
            return Vec::new();
        }
        let phase_ms = (now_ms % self.duration_ms).max(0) as f32;
        let t = phase_ms / self.duration_ms as f32;
        // 定位 [i, i+1] 区间：第一个 offset >= t 的帧为右端。
        let mut hi = 0;
        while hi < self.keyframes.len() && self.keyframes[hi].offset < t {
            hi += 1;
        }
        if hi == 0 {
            // t 落在首帧之前或等于首帧 → 输出首帧 props（静态）。
            return self.keyframes[0]
                .props
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
        }
        if hi >= self.keyframes.len() {
            // 超过最后一帧 → 输出末帧 props。
            let last = &self.keyframes[self.keyframes.len() - 1];
            return last.props.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        }
        let lo = hi - 1;
        let a = &self.keyframes[lo];
        let b = &self.keyframes[hi];
        let span = b.offset - a.offset;
        let local = if span > 0.0 { (t - a.offset) / span } else { 0.0 };
        // 对左帧出现的每个属性插值；右帧缺失的属性视为保持左帧值。
        let mut out = Vec::new();
        for (prop, raw) in &a.props {
            let Some(from) = AnimValue::parse_key(prop, raw) else {
                out.push((prop.clone(), raw.clone()));
                continue;
            };
            let to = b
                .props
                .get(prop)
                .and_then(|r| AnimValue::parse_key(prop, r))
                .unwrap_or_else(|| from.clone());
            out.push((prop.clone(), from.lerp(&to, local).to_prop()));
        }
        out
    }
}

/// 解析 animation 标量（如 "blink 1.06s infinite"），只接受内置 blink 动画。
fn parse_duration_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    if let Some(v) = s.strip_suffix("ms") {
        return v.trim().parse::<f64>().ok().map(|x| x as i64);
    }
    if let Some(v) = s.strip_suffix('s') {
        return v.trim().parse::<f64>().ok().map(|x| (x * 1000.0) as i64);
    }
    s.parse::<f64>().ok().map(|x| (x * 1000.0) as i64)
}

/// 从 animation 简写串的 token 解析 (duration_ms, iterations)，与是否带 name 无关。
/// 正整数 token 视为 iterations，infinite 视为 -1，带单位/裸浮点视为 duration。
fn parse_animation_timing(toks: &[&str]) -> (i64, i64) {
    let mut duration_ms = 0i64;
    let mut iterations = -1i64;
    for t in toks {
        if *t == "infinite" {
            iterations = -1;
            continue;
        }
        if let Ok(n) = t.parse::<i64>() {
            if n > 0 {
                iterations = n;
                continue;
            }
        }
        if let Some(d) = parse_duration_ms(t) {
            if d > 0 {
                duration_ms = d;
            }
        }
    }
    (duration_ms, iterations)
}

pub fn parse_animation(s: &str) -> Option<AnimationSpec> {
    let lowered = s.trim().to_ascii_lowercase();
    let toks: Vec<&str> = lowered.split_whitespace().collect();
    if toks.is_empty() || toks[0] != "blink" {
        return None;
    }
    let (duration_ms, iterations) = parse_animation_timing(&toks[1..]);
    if duration_ms > 0 {
        Some(AnimationSpec {
            duration_ms,
            iterations,
            keyframes: Vec::new(),
        })
    } else {
        None
    }
}

/// 解析无内置 name 的自定义 animation 简写串。gox-core 的 AnimationStyle 在
/// 内嵌 keyframes 时展平出的 animation 串形如 "2000ms 3"（无 name），此前
/// 仅认 blink 的 parse_animation 会拒收，导致自定义动画的时长/次数静默丢失。
/// 只在解析出有效 duration 时接受，避免把任意字符串误判为动画。
fn parse_custom_animation(s: &str) -> Option<AnimationSpec> {
    let lowered = s.trim().to_ascii_lowercase();
    let toks: Vec<&str> = lowered.split_whitespace().collect();
    if toks.is_empty() {
        return None;
    }
    let (duration_ms, iterations) = parse_animation_timing(&toks);
    if duration_ms > 0 {
        Some(AnimationSpec {
            duration_ms,
            iterations,
            keyframes: Vec::new(),
        })
    } else {
        None
    }
}

/// animation 简写串 → spec 的内容寻址缓存（blink 内置 + 无 name 自定义简写）。
///
/// animation 串由编译期静态 AnimationStyle lower 而来；但 `animation_from_props`
/// 每帧会被 `tree_has_animation` 与 `Animator::apply` 各调用一次，同一串反复
/// `to_ascii_lowercase` + `split_whitespace` 解析。以串本身为 key，命中 clone
/// 缓存值。缓存的 spec 不含 keyframes（关键帧由 parse_keyframes 单独填），
/// 因此与是否内嵌关键帧无关。上限防止异常动态串无界增长。
const ANIMATION_CACHE_MAX: usize = 512;

thread_local! {
    static ANIMATION_CACHE: std::cell::RefCell<HashMap<String, Option<AnimationSpec>>> =
        std::cell::RefCell::new(HashMap::new());
}

fn parse_animation_spec(s: &str) -> Option<AnimationSpec> {
    ANIMATION_CACHE.with(|cache| {
        if let Some(v) = cache.borrow().get(s) {
            return v.clone();
        }
        let parsed = parse_animation(s).or_else(|| parse_custom_animation(s));
        let mut c = cache.borrow_mut();
        if c.len() >= ANIMATION_CACHE_MAX {
            c.clear();
        }
        c.insert(s.to_string(), parsed.clone());
        parsed
    })
}

/// animation-keyframes JSON 串 → 解析结果的内容寻址缓存。
///
/// 关键帧来自编译期静态 struct，逻辑上只需要解析一次；但 Rust 采样每帧都会
/// 经 `animation_from_props` 重新解析同一个串（tree_has_animation + apply 各一次）。
/// 以 JSON 串本身为 key（串变则 key 变，天然正确、无需显式失效），命中直接 clone
/// 缓存值。线程局部存储保证无锁；Vec<Keyframe> 全为 Send 类型，不影响 Renderer
/// 移交 present 线程。cache 有上限，防止异常情况动态串导致无界增长。
const KEYFRAMES_CACHE_MAX: usize = 512;

thread_local! {
    static KEYFRAMES_CACHE: std::cell::RefCell<HashMap<String, Vec<Keyframe>>> =
        std::cell::RefCell::new(HashMap::new());
}

/// 解析 animation-keyframes JSON 串，带内容寻址缓存。
/// 非法/空也缓存为空表（静默回退，不 panic）。offset 支持 0..1 或 "0%" 形式。
fn parse_keyframes(json: &str) -> Vec<Keyframe> {
    KEYFRAMES_CACHE.with(|cache| {
        if let Some(v) = cache.borrow().get(json) {
            return v.clone();
        }
        let parsed = parse_keyframes_uncached(json);
        let mut c = cache.borrow_mut();
        if c.len() >= KEYFRAMES_CACHE_MAX {
            c.clear();
        }
        c.insert(json.to_string(), parsed.clone());
        parsed
    })
}

/// 真正的解析逻辑（无缓存）。非法/空返回空表，不 panic。
fn parse_keyframes_uncached(json: &str) -> Vec<Keyframe> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let Some(arr) = v.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let offset = obj
            .get("offset")
            .and_then(|x| match x {
                serde_json::Value::String(s) => parse_offset(s),
                serde_json::Value::Number(n) => n.as_f64().map(|f| f as f32),
                _ => None,
            })
            .unwrap_or(0.0);
        let mut props = HashMap::new();
        if let Some(p) = obj.get("props").and_then(|x| x.as_object()) {
            for (k, val) in p {
                let s = match val {
                    serde_json::Value::String(x) => x.clone(),
                    serde_json::Value::Number(x) => x.to_string(),
                    serde_json::Value::Bool(x) => x.to_string(),
                    _ => continue,
                };
                props.insert(k.clone(), s);
            }
        }
        out.push(Keyframe { offset, props });
    }
    // gox-core 编码关键帧时按书写顺序输出、不排序；采样器依赖 offset 升序定位
    // 帧区间，故此处必须排序（稳定排序保留重复 offset 的原始先后）。
    out.sort_by(|a, b| a.offset.partial_cmp(&b.offset).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// offset 字符串："0.5" → 0.5；"50%" → 0.5。
fn parse_offset(s: &str) -> Option<f32> {
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        return pct.trim().parse::<f32>().ok().map(|v| v / 100.0);
    }
    s.parse::<f32>().ok()
}

/// 从节点 props 读取 animation 并解析（含内嵌关键帧）。
/// animation-keyframes 可独立于 animation 简写串存在：若简写串缺失但关键帧存在，
/// 用默认时长（1s）构造 spec，保证自定义帧动画在无简写时也能跑。
pub fn animation_from_props(n: &SceneNode) -> Option<AnimationSpec> {
    let mut spec = n
        .props
        .get("animation")
        .and_then(|s| parse_animation_spec(s))
        .unwrap_or(AnimationSpec {
            duration_ms: 1000,
            iterations: -1,
            keyframes: Vec::new(),
        });
    if let Some(json) = n.props.get("animation-keyframes") {
        spec.keyframes = parse_keyframes(json);
    }
    if spec.duration_ms <= 0 || (spec.keyframes.is_empty() && !n.props.contains_key("animation")) {
        return None;
    }
    Some(spec)
}

/// 扫描整棵树是否存在活跃的声明式动画。用于渲染前置判断：周期动画无外部事件
/// 唤醒，即使 transition 静止也必须进入全量重建路径逐帧采样。
pub fn tree_has_animation(n: &SceneNode) -> bool {
    if animation_from_props(n).is_some() {
        return true;
    }
    n.children.iter().any(tree_has_animation)
}

pub fn parse_px(s: &str) -> Option<f32> {
    s.trim().trim_end_matches("px").trim().parse::<f32>().ok()
}

/// 解析 CSS 百分比（如 "50%" → 50），返回 0..100 的百分数值（非 0..1）。
/// 用于 border-radius:50% 等相对盒子尺寸的样式；非百分比返回 None。
pub fn parse_percent(s: &str) -> Option<f32> {
    let s = s.trim();
    s.strip_suffix('%')
        .and_then(|v| v.trim().parse::<f32>().ok())
}

/// CSS 1~4 值简写解析（padding/margin 通用）：1 值=四边，2 值=上下/左右，
/// 3 值=上/左右/下，4 值=上右下左。返回 [top, right, bottom, left]。
/// 任一分量非法则整体返回 None（与 Go 端 cssbox.Float32s 语义一致）。
pub fn parse_edges(s: &str) -> Option<[f32; 4]> {
    let parts: Vec<f32> = s
        .split_whitespace()
        .map(|t| t.trim().trim_end_matches("px").trim().parse::<f32>())
        .collect::<Result<_, _>>()
        .ok()?;
    match parts.len() {
        1 => {
            let v = parts[0];
            Some([v, v, v, v])
        }
        2 => Some([parts[0], parts[1], parts[0], parts[1]]),
        3 => Some([parts[0], parts[1], parts[2], parts[1]]),
        4 => Some([parts[0], parts[1], parts[2], parts[3]]),
        _ => None,
    }
}

/// CSS white-space:normal/nowrap 折叠语义：连续空白折叠成单个空格并去首尾。
/// 默认（未声明/pre/pre-wrap）保持逐字节渲染——编辑器代码行缩进依赖原样空格。
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// pre-line 折叠语义：行内连续空白折叠成单空格、去行首尾，但保留 `\n` 硬换行。
/// （normal/nowrap 会连 \n 一起折叠；pre-line 必须保留，否则多行结构丢失。）
pub fn collapse_whitespace_keep_newlines(text: &str) -> String {
    text.split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

/// 报告 white-space 值是否启用空白折叠。
pub fn white_space_collapses(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "normal" | "nowrap" | "pre-line")
}

/// 报告 white-space 值是否禁止自动折行（nowrap / pre 不折，仍按显式 \n）。
pub fn white_space_nowrap(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "nowrap" | "pre")
}

/// 解析超长英文单词是否允许逐字符硬断（CSS 继承属性 word-break / overflow-wrap）。
/// - `word-break:break-all` → 允许；`word-break:normal|keep-all` → 不允许。
/// - `overflow-wrap:break-word|anywhere` → 允许；`overflow-wrap:normal` → 不允许。
/// - `word-wrap` 是 overflow-wrap 的旧别名，同义。
/// 返回 None 表示该键未声明（走继承）；Some(true)=Break / Some(false)=Keep。
pub fn long_word_break_of(v: &str) -> Option<bool> {
    match v.trim().to_ascii_lowercase().as_str() {
        "break-all" | "break-word" | "anywhere" => Some(true),
        "normal" | "keep-all" => Some(false),
        _ => None,
    }
}

/// text-overflow 是否启用省略号（CSS 继承属性，值 "ellipsis"）。
pub fn text_overflow_ellipsis(v: &str) -> bool {
    v.trim().eq_ignore_ascii_case("ellipsis")
}

/// 解析 line-clamp 行数（CSS -webkit-line-clamp，正整数；0/非法/auto=不限）。
/// GX 用 line-clamp，语义同 -webkit-line-clamp。
pub fn line_clamp_of(v: &str) -> usize {
    let s = v.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("none") {
        return 0;
    }
    s.parse::<f32>().ok().filter(|&n| n > 0.0).map(|n| n as usize).unwrap_or(0)
}

/// 报告 text-decoration / text-decoration-line 值是否含删除线（line-through）。
/// 大小写不敏感，支持空格分隔多值（如 "underline line-through"）；与 Skia 端
/// hasStrikethrough、Web 浏览器原生语义一致。
pub fn has_strikethrough_str(v: &str) -> bool {
    v.split_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("line-through"))
}

/// 报告 text-decoration / text-decoration-line 值是否含下划线（underline）。
/// 大小写不敏感，支持空格分隔多值（如 "underline line-through"）；
/// IME 组字态的 preedit span 用 underline 标记临时串——必须与 Skia/Web 端一致绘制。
pub fn has_underline_str(v: &str) -> bool {
    v.split_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("underline"))
}

/// 从 props 解析字重：font-weight（CSS 标准）优先，weight（仓库历史约定）兜底。
/// "bold"/"bolder" → 700；数值 100..900 原样（clamp 到合法区间）。未声明返回 None。
pub fn font_weight_from_props(props: &std::collections::HashMap<String, String>) -> Option<u32> {
    let raw = props.get("font-weight").or_else(|| props.get("weight"))?;
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        return None;
    }
    if t == "bold" || t == "bolder" {
        return Some(700);
    }
    if t == "normal" || t == "lighter" {
        return Some(400);
    }
    let v: f32 = t.trim_end_matches("px").parse().ok()?;
    Some(v.clamp(100.0, 900.0) as u32)
}

/// text-align 值 → 0=left/start（默认）、1=center、2=right/end。
pub fn text_align_of(s: &str) -> u8 {
    match s.trim().to_ascii_lowercase().as_str() {
        "center" => 1,
        "right" | "end" => 2,
        _ => 0,
    }
}

/// line-height 解析：无单位数值（<4，如 1.5）按字号倍数；带 px 的数值（>=4）
/// 按绝对像素。返回 (倍数, 像素)，未设置/非法返回 (0.0, 0.0)。
pub fn line_height_of(s: &str) -> (f32, f32) {
    let Some(v) = parse_px(s) else {
        return (0.0, 0.0);
    };
    if v <= 0.0 {
        return (0.0, 0.0);
    }
    if v < 4.0 {
        (v, 0.0)
    } else {
        (0.0, v)
    }
}

/// CSS text-align 落笔偏移：内容宽 tw 小于盒宽 w 时 center/right 生效。
pub fn align_offset(align: u8, w: f32, tw: f32) -> f32 {
    if tw <= 0.0 || tw >= w {
        return 0.0;
    }
    match align {
        1 => (w - tw) / 2.0,
        2 => w - tw,
        _ => 0.0,
    }
}

fn prop<'a>(n: &'a SceneNode, k: &str) -> Option<&'a str> {
    n.props.get(k).map(|s| s.as_str())
}

fn num(v: &str) -> Option<f32> {
    parse_px(v)
}

pub fn parse_style(n: &SceneNode) -> Style {
    let mut s = Style::default();
    if let Some(v) = prop(n, "opacity").and_then(num) {
        s.opacity = v.clamp(0.0, 1.0);
    }
    if let Some(v) = prop(n, "position") {
        let v = v.trim().to_ascii_lowercase();
        if v == "absolute" {
            s.position = Position::Absolute;
        } else if v == "sticky" {
            s.position = Position::Sticky;
        }
    }
    for (i, k) in ["top", "right", "bottom", "left"].iter().enumerate() {
        if let Some(v) = prop(n, k) {
            if v.trim().eq_ignore_ascii_case("auto") {
                s.inset[i] = f32::NAN;
            } else if let Some(x) = num(v) {
                s.inset[i] = x;
            }
        }
    }
    // overflow shorthand 先设两轴，overflow-x/overflow-y 再逐轴覆盖（CSS 级联顺序）。
    let mut ov_x = Overflow::Visible;
    let mut ov_y = Overflow::Visible;
    if let Some(v) = prop(n, "overflow") {
        ov_x = parse_overflow_value(v);
        ov_y = ov_x;
    }
    if let Some(v) = prop(n, "overflow-x") {
        ov_x = parse_overflow_value(v);
    }
    if let Some(v) = prop(n, "overflow-y") {
        ov_y = parse_overflow_value(v);
    }
    s.overflow = merge_overflow(ov_x, ov_y);
    if let Some(v) = prop(n, "scroll-top").and_then(num) {
        s.scroll_top = v;
    }
    if let Some(v) = prop(n, "scroll-left").and_then(num) {
        s.scroll_left = v;
    }
    if let Some(v) = prop(n, "transform") {
        s.transform = parse_transform(v);
    }
    let mut has_box_shadow = false;
    if let Some(v) = prop(n, "box-shadow") {
        if !v.trim().is_empty() && !v.trim().eq_ignore_ascii_case("none") {
            s.shadow = parse_box_shadow(v);
            has_box_shadow = s.shadow.is_some();
        }
    }
    // RN 拆分阴影（shadowColor/shadowOffset{x,y}/shadowOpacity/shadowRadius）：
    // GX 静态 prop 只传字符串，offset 扁平化为 shadow-offset-x/y。无显式 box-shadow
    // 时合成到 BoxShadow，复用现有绘制管线（与 Skia rnShadowFromProps 同口径）。
    if !has_box_shadow {
        if let Some(sh) = rn_shadow_from_node(n) {
            s.shadow = Some(sh);
        }
    }
    if let Some(v) = prop(n, "transition") {
        s.transition = parse_transition(v);
    }
    if let Some(v) = prop(n, "z-index").and_then(num) {
        s.z_index = v as i32;
    }
    s.bg_image = crate::background::parse_background_image(&n.props);
    s
}

pub fn parse_transform(s: &str) -> Transform {
    let mut t = Transform::default();
    let low = s.to_ascii_lowercase();
    if let Some(i) = low.find("translate(") {
        if let Some(j) = s[i..].find(')') {
            let inner = &s[i + "translate(".len()..i + j];
            let parts: Vec<&str> = inner.split(',').collect();
            if let Some(v) = parts.get(0).and_then(|x| num(x)) {
                t.translate_x = v;
            }
            if let Some(v) = parts.get(1).and_then(|x| num(x)) {
                t.translate_y = v;
            }
        }
    }
    if let Some(i) = low.find("translatex(") {
        if let Some(j) = s[i..].find(')') {
            if let Some(v) = num(&s[i + "translatex(".len()..i + j]) {
                t.translate_x = v;
            }
        }
    }
    if let Some(i) = low.find("translatey(") {
        if let Some(j) = s[i..].find(')') {
            if let Some(v) = num(&s[i + "translatey(".len()..i + j]) {
                t.translate_y = v;
            }
        }
    }
    if let Some(i) = low.find("scale(") {
        if let Some(j) = s[i..].find(')') {
            let inner = &s[i + "scale(".len()..i + j];
            let parts: Vec<&str> = inner.split(',').collect();
            if let Some(v) = parts.get(0).and_then(|x| num(x)) {
                if v > 0.0 {
                    t.scale = v;
                }
            }
            // CSS scale(sx, sy) 双参数：第二参数落到 scale_y 比值。
            if let Some(v) = parts.get(1).and_then(|x| num(x)) {
                if v > 0.0 {
                    t.scale_y = v / t.scale;
                }
            }
        }
    }
    // RN transform:[{scaleX:x}] / [{scaleY:y}]，非等比缩放。
    if let Some(i) = low.find("scalex(") {
        if let Some(j) = s[i..].find(')') {
            if let Some(v) = num(&s[i + "scalex(".len()..i + j]) {
                t.scale_x = v;
            }
        }
    }
    if let Some(i) = low.find("scaley(") {
        if let Some(j) = s[i..].find(')') {
            if let Some(v) = num(&s[i + "scaley(".len()..i + j]) {
                t.scale_y = v;
            }
        }
    }
    if let Some(i) = low.find("rotate(") {
        if let Some(j) = s[i..].find(')') {
            t.rotate = parse_angle(&s[i + "rotate(".len()..i + j]);
        }
    }
    t
}

/// 解析 CSS/RN 角度：deg（默认）、rad、turn，返回度数。
fn parse_angle(v: &str) -> f32 {
    let s = v.trim().to_ascii_lowercase();
    let (num_s, factor) = if let Some(x) = s.strip_suffix("deg") {
        (x.trim(), 1.0)
    } else if let Some(x) = s.strip_suffix("rad") {
        (x.trim(), 180.0 / std::f32::consts::PI)
    } else if let Some(x) = s.strip_suffix("turn") {
        (x.trim(), 360.0)
    } else {
        (s.as_str(), 1.0)
    };
    num(num_s).map(|n| n * factor).unwrap_or(0.0)
}

/// 解析 "offsetX offsetY blur spread color"；spread/color 可省略。
/// 把 RN 拆分阴影属性合成 BoxShadow（对齐 React Native View shadow props）：
/// shadowColor → 颜色，shadowOpacity(0..1) → alpha，shadow-offset-x/y → offset，
/// shadowRadius → blur，spread 恒 0（RN 无 spread 概念）。
/// 至少声明 offset 或 radius 之一才生效。
fn rn_shadow_from_node(n: &crate::scene::SceneNode) -> Option<BoxShadow> {
    let ox = prop(n, "shadow-offset-x").and_then(num);
    let oy = prop(n, "shadow-offset-y").and_then(num);
    let radius = prop(n, "shadow-radius").and_then(num);
    let opacity = prop(n, "shadow-opacity").and_then(num);
    if ox.is_none() && oy.is_none() && radius.is_none() {
        return None;
    }
    let mut color = prop(n, "shadow-color")
        .and_then(parse_color_rgba)
        .unwrap_or((0, 0, 0, 255)); // RN 默认黑色
    if let Some(op) = opacity {
        color.3 = (op.clamp(0.0, 1.0) * 255.0) as u8;
    }
    Some(BoxShadow {
        offset_x: ox.unwrap_or(0.0),
        offset_y: oy.unwrap_or(0.0),
        blur: radius.unwrap_or(0.0),
        spread: 0.0,
        color,
    })
}

pub fn parse_box_shadow(s: &str) -> Option<BoxShadow> {
    let fields: Vec<&str> = s.split_whitespace().collect();
    if fields.len() < 2 {
        return None;
    }
    let mut nums = Vec::new();
    let mut color = (0u8, 0u8, 0u8, 90u8);
    for f in &fields {
        if let Some(c) = parse_color_rgba(f) {
            color = c;
            continue;
        }
        if let Some(v) = num(f) {
            nums.push(v);
        } else {
            break;
        }
    }
    if nums.len() < 2 {
        return None;
    }
    Some(BoxShadow {
        offset_x: nums[0],
        offset_y: nums[1],
        blur: *nums.get(2).unwrap_or(&0.0),
        spread: *nums.get(3).unwrap_or(&0.0),
        color,
    })
}

/// 解析颜色，返回 (r,g,b,a)。支持 #rgb/#rrggbb/#rrggbbaa/rgb()/rgba()/命名色。
pub fn parse_color_rgba(s: &str) -> Option<(u8, u8, u8, u8)> {
    let s = s.trim().to_ascii_lowercase();
    if let Some(h) = s.strip_prefix('#') {
        let expand = |x: &str| -> String {
            if x.len() == 3 {
                x.chars().map(|c| format!("{}{}", c, c)).collect()
            } else {
                x.to_string()
            }
        };
        let h = expand(h);
        if h.len() == 6 {
            return Some((
                u8::from_str_radix(&h[0..2], 16).ok()?,
                u8::from_str_radix(&h[2..4], 16).ok()?,
                u8::from_str_radix(&h[4..6], 16).ok()?,
                255,
            ));
        }
        if h.len() == 8 {
            return Some((
                u8::from_str_radix(&h[0..2], 16).ok()?,
                u8::from_str_radix(&h[2..4], 16).ok()?,
                u8::from_str_radix(&h[4..6], 16).ok()?,
                u8::from_str_radix(&h[6..8], 16).ok()?,
            ));
        }
    }
    if s.starts_with("rgba(") && s.ends_with(')') {
        let p: Vec<&str> = s[5..s.len() - 1].split(',').collect();
        if p.len() == 4 {
            let r = p[0].trim().parse().ok()?;
            let g = p[1].trim().parse().ok()?;
            let b = p[2].trim().parse().ok()?;
            let a: f32 = p[3].trim().parse().ok()?;
            let av = if a > 1.0 { a as u8 } else { (a * 255.0) as u8 };
            return Some((r, g, b, av));
        }
    }
    if s.starts_with("rgb(") && s.ends_with(')') {
        let p: Vec<&str> = s[4..s.len() - 1].split(',').collect();
        if p.len() == 3 {
            return Some((
                p[0].trim().parse().ok()?,
                p[1].trim().parse().ok()?,
                p[2].trim().parse().ok()?,
                255,
            ));
        }
    }
    Some(match s.as_str() {
        "white" => (255, 255, 255, 255),
        "black" => (0, 0, 0, 255),
        "red" => (220, 40, 40, 255),
        "green" => (40, 180, 60, 255),
        "blue" => (40, 90, 220, 255),
        "gray" | "grey" => (128, 128, 128, 255),
        "yellow" => (230, 200, 40, 255),
        _ => return None,
    })
}

/// 解析时长 token（"300ms" / "0.4s" / "400" 无单位视为 ms）。失败返回 None。
fn parse_duration_token(t: &str) -> Option<f32> {
    if let Some(x) = t.strip_suffix("ms") {
        return x.parse::<f32>().ok();
    }
    if let Some(x) = t.strip_suffix('s') {
        return x.parse::<f32>().ok().map(|v| v * 1000.0);
    }
    t.parse::<f32>().ok()
}

/// 解析 "cubic-bezier(x1,y1,x2,y2)"：x1/x2 钳到 0..=1（CSS 规范要求，保证 x(s) 单调），
/// y1/y2 不钳（允许过冲）。非法返回 None。
fn parse_cubic_bezier(t: &str) -> Option<Easing> {
    let low = t.to_ascii_lowercase();
    let inner = low.strip_prefix("cubic-bezier(")?.strip_suffix(')')?;
    let p: Vec<&str> = inner.split(',').collect();
    if p.len() != 4 {
        return None;
    }
    let x1 = p[0].trim().parse::<f32>().ok()?;
    let y1 = p[1].trim().parse::<f32>().ok()?;
    let x2 = p[2].trim().parse::<f32>().ok()?;
    let y2 = p[3].trim().parse::<f32>().ok()?;
    if !x1.is_finite() || !y1.is_finite() || !x2.is_finite() || !y2.is_finite() {
        return None;
    }
    Some(Easing::CubicBezier(
        x1.clamp(0.0, 1.0),
        y1,
        x2.clamp(0.0, 1.0),
        y2,
    ))
}

/// 把 transition 声明按顶层逗号切段，跳过 cubic-bezier(...) 内部的逗号。
fn split_transition_segments(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                if depth > 0 {
                    depth -= 1;
                }
            }
            ',' if depth == 0 => {
                out.push(s[start..i].to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[start..].to_string());
    out
}

/// 把一段 transition 声明切成 token，cubic-bezier(...) 整体作为一个 token
/// （按顶层空白切，括号内空白不切）。
fn transition_tokens(seg: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in seg.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                if depth > 0 {
                    depth -= 1;
                }
                cur.push(c);
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// transition 简写串 → 解析结果的内容寻址缓存。
///
/// transition 串编译期静态，但 `Animator::apply_node` 每帧对每个声明了 transition
/// 的节点都调一次（高刷下 120~144 次/秒），同一串反复切分/小写化/token 解析。
/// 以串本身为 key，命中 clone 缓存值。保留 `parse_transition` 的 pub 签名，
/// 原逻辑移入 `parse_transition_uncached`，所有调用点与测试自动走缓存。
const TRANSITION_CACHE_MAX: usize = 512;

thread_local! {
    static TRANSITION_CACHE: std::cell::RefCell<HashMap<String, Vec<TransitionItem>>> =
        std::cell::RefCell::new(HashMap::new());
}

pub fn parse_transition(s: &str) -> Vec<TransitionItem> {
    // 空串/"none" 在真实场景占绝大多数节点；直解本就零分配，进缓存反而要
    // borrow + hash + clone 空 Vec，得不偿失（基准：apply 143→172us 退化）。
    if s.trim().is_empty() || s.trim().eq_ignore_ascii_case("none") {
        return Vec::new();
    }
    TRANSITION_CACHE.with(|cache| {
        if let Some(v) = cache.borrow().get(s) {
            return v.clone();
        }
        let parsed = parse_transition_uncached(s);
        let mut c = cache.borrow_mut();
        if c.len() >= TRANSITION_CACHE_MAX {
            c.clear();
        }
        c.insert(s.to_string(), parsed.clone());
        parsed
    })
}

fn parse_transition_uncached(s: &str) -> Vec<TransitionItem> {
    let mut out = Vec::new();
    for seg in split_transition_segments(s) {
        let seg = seg.trim();
        if seg.is_empty() || seg.eq_ignore_ascii_case("none") {
            continue;
        }
        let mut it = TransitionItem {
            property: String::new(),
            duration: 0.0,
            delay: 0.0,
            easing: Easing::Ease,
            spring: None,
        };
        // CSS 简写中两个时长按出现顺序为 duration、delay。
        let mut durations_seen = 0;
        for tok in transition_tokens(seg) {
            let t = tok.to_ascii_lowercase();
            if t.starts_with("spring") || t == "snappy" || t == "smooth" || t == "bouncy" {
                // Apple spring：交给统一物理引擎解析（对齐 Skia/Core）。
                if let Some(spec) = crate::spring::parse(&t) {
                    it.spring = Some(spec);
                }
            } else if let Some(cb) = parse_cubic_bezier(&t) {
                it.easing = cb;
            } else if let Some(v) = parse_duration_token(&t) {
                if durations_seen == 0 {
                    it.duration = v;
                } else if durations_seen == 1 {
                    it.delay = v;
                }
                durations_seen += 1;
            } else {
                match t.as_str() {
                    "linear" => it.easing = Easing::Linear,
                    "ease-in" => it.easing = Easing::EaseIn,
                    "ease-out" => it.easing = Easing::EaseOut,
                    "ease-in-out" => it.easing = Easing::EaseInOut,
                    "ease" => it.easing = Easing::Ease,
                    _ => {
                        if it.property.is_empty() {
                            it.property = t.clone();
                        }
                    }
                }
            }
        }
        if !it.property.is_empty() && (it.duration > 0.0 || it.spring.is_some()) {
            out.push(it);
        }
    }
    out
}

/// 三次贝塞尔在参数 s 处的取值：3(1-s)²s·p1 + 3(1-s)s²·p2 + s³。
/// p0=0、p3=1 固定（CSS cubic-bezier 曲线端点恒为 (0,0) 与 (1,1)）。
#[inline]
fn cubic_bezier_at(s: f32, p1: f32, p2: f32) -> f32 {
    let one_s = 1.0 - s;
    3.0 * one_s * one_s * s * p1 + 3.0 * one_s * s * s * p2 + s * s * s
}

/// 三次贝塞尔在参数 s 处的导数，用于牛顿迭代。
#[inline]
fn cubic_bezier_slope(s: f32, p1: f32, p2: f32) -> f32 {
    let one_s = 1.0 - s;
    3.0 * one_s * one_s * p1 + 6.0 * one_s * s * (p2 - p1) + 3.0 * s * s * (1.0 - p2)
}

/// 求 Web 标准 cubic-bezier(x1,y1,x2,y2) 在进度 t（时间比 0..=1）下的输出。
///
/// 算法：解 x(s)=t 得参数 s，再取 y(s)。先用牛顿迭代（8 步，收敛快），
/// 导数退化时回退二分（16 步，稳定）。x1/x2 被 parse_transition 约束在 0..=1，
/// 保证 x(s) 单调、解唯一。端点直接返回，规避浮点误差。
pub fn easing_value(e: Easing, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t == 0.0 || t == 1.0 {
        return t;
    }
    let (x1, y1, x2, y2) = e.points();
    if x1 == y1 && x2 == y2 {
        return t; // linear 特例
    }
    // 牛顿迭代
    let mut s = t;
    let mut solved = false;
    for _ in 0..8 {
        let x = cubic_bezier_at(s, x1, x2) - t;
        if x.abs() < 1e-6 {
            solved = true;
            break;
        }
        let d = cubic_bezier_slope(s, x1, x2);
        if d.abs() < 1e-6 {
            break; // 退化，交给二分
        }
        s -= x / d;
        s = s.clamp(0.0, 1.0);
    }
    if !solved {
        // 二分兜底：x(s) 在 0..1 单调
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        s = t;
        for _ in 0..24 {
            let cx = cubic_bezier_at(s, x1, x2);
            if (cx - t).abs() < 1e-6 {
                break;
            }
            if cx < t {
                lo = s;
            } else {
                hi = s;
            }
            s = (lo + hi) * 0.5;
        }
    }
    cubic_bezier_at(s.clamp(0.0, 1.0), y1, y2)
}

// ---------- 伪状态样式覆盖（&:hover / &:active） ----------
//
// host 把样式表展平后，普通属性直出为 props，伪状态子表编码成
// props["&:hover"] = `{"bg":"#2563eb"}` 这样的 JSON 串。本节在布局/绘制前，
// 按当前命中的 hovered/active 节点把对应子表覆盖进一棵临时树副本，
// 与 Animator::apply 同构——不污染常驻镜像树，下一帧状态变了自动还原。

/// 伪状态子表 JSON → KV 列表的内容寻址缓存。与关键帧同理：子样式表由
/// encodeSubStyle 编码、编译期静态，但每帧命中节点都要解析一次。以串为 key，
/// 命中 clone 缓存值；None 表示非法 JSON，同样缓存（静默回退语义不变）。
const PSEUDO_CACHE_MAX: usize = 512;

thread_local! {
    static PSEUDO_JSON_CACHE: std::cell::RefCell<HashMap<String, Option<Vec<(String, String)>>>> =
        std::cell::RefCell::new(HashMap::new());
}

fn parse_pseudo_json(json: &str) -> Option<Vec<(String, String)>> {
    PSEUDO_JSON_CACHE.with(|cache| {
        if let Some(v) = cache.borrow().get(json) {
            return v.clone();
        }
        let parsed = parse_pseudo_json_uncached(json);
        let mut c = cache.borrow_mut();
        if c.len() >= PSEUDO_CACHE_MAX {
            c.clear();
        }
        c.insert(json.to_string(), parsed.clone());
        parsed
    })
}

fn parse_pseudo_json_uncached(json: &str) -> Option<Vec<(String, String)>> {
    let obj = serde_json::from_str::<serde_json::Value>(json).ok()?;
    let map = obj.as_object()?;
    let mut out = Vec::with_capacity(map.len());
    for (k, v) in map {
        let s = match v {
            serde_json::Value::String(x) => x.clone(),
            serde_json::Value::Number(x) => x.to_string(),
            serde_json::Value::Bool(x) => x.to_string(),
            _ => continue,
        };
        out.push((k.clone(), s));
    }
    Some(out)
}

/// 把某个节点的伪状态子表覆盖进它的 props。伪状态 key 用 "&:"，兼容旧 "$:"。
/// 返回是否发生了覆盖（供调用方决定是否要重建 DisplayList）。
fn overlay_pseudo(props: &mut std::collections::HashMap<String, String>, pseudo: &str) -> bool {
    let val = props
        .get(pseudo)
        .or_else(|| props.get(&pseudo.replacen("&:", "$:", 1)))
        .cloned();
    let Some(json) = val else {
        return false;
    };
    let Some(kvs) = parse_pseudo_json(&json) else {
        return false;
    };
    let mut changed = false;
    for (k, s) in kvs {
        props.insert(k, s);
        changed = true;
    }
    changed
}

/// 判断节点是否禁用。props 由 host 原样透传，禁用标记兼容 bool 与字符串：
/// "true"/"1" 视为禁用；其余（含缺省、"false"/"0"）视为启用。
fn is_disabled(n: &SceneNode) -> bool {
    match n
        .props
        .get("disabled")
        .map(|s| s.trim().to_ascii_lowercase())
    {
        Some(v) => v == "true" || v == "1",
        None => false,
    }
}

/// 按当前交互状态生成一棵 props 被伪状态覆盖的临时树。
///
/// 覆盖顺序（后者覆盖前者同名属性）：
///   hover → focus → active → disabled
/// 即 active 强于 hover/focus，disabled 又强于三者（禁用态应盖过任何交互态）。
/// 与 Animator::apply 同构：只克隆命中节点的 props，不污染常驻镜像树。
///
/// - hovered / active / focused 为当前命中的节点 ID（None 表示无此状态）。
/// - disabled 是节点自身的持久属性（props["disabled"]），无需外部载体：
///   即便鼠标悬停或聚焦，禁用节点的 &:disabled 都应生效并覆盖交互态。
/// 未命中或节点无对应伪状态子表时返回 clone（语义等价，调用方统一处理）。
pub fn apply_pseudo_state(
    root: &SceneNode,
    hovered: Option<&str>,
    active: Option<&str>,
    focused: Option<&str>,
) -> SceneNode {
    // 一次构造：各字段克隆一次，children 由递归结果直接填充。
    // 旧实现 `n.clone()` 后又对每个子节点 `c.clone()` 再递归（内部再 clone），
    // 每节点被克隆三次；高刷动画帧每帧都要走这条路径，纯属浪费。
    let mut out = root.clone();
    apply_pseudo_state_inplace(&mut out, hovered, active, focused);
    out
}

/// 原地版伪状态覆盖：直接在给定树上改写 props，不做任何整树克隆。
///
/// 供 `Animator::apply` 已经产出的临时树使用——那棵树本就一次性、用完即弃，
/// 再整棵 clone 一遍纯属浪费（高刷每帧一次）。常驻镜像树不传进来，安全性由
/// 调用方保证。覆盖顺序与 `apply_pseudo_state` 完全一致：hover→focus→active→disabled。
pub fn apply_pseudo_state_inplace(
    root: &mut SceneNode,
    hovered: Option<&str>,
    active: Option<&str>,
    focused: Option<&str>,
) {
    fn walk(
        n: &mut SceneNode,
        hovered: Option<&str>,
        active: Option<&str>,
        focused: Option<&str>,
    ) {
        // 交互态匹配：nid 优先（GRX3 整数身份）、id 字符串兜底（GRX1/测试）。
        // 借用拆开：先按不可变引用判定命中与禁用，再可变覆盖 props。
        let hit = |target: &Option<&str>| target.map(|t| n.matches(t)).unwrap_or(false);
        let do_hover = hit(&hovered);
        let do_focus = hit(&focused);
        let do_active = hit(&active);
        let do_disabled = is_disabled(n);
        // 交互态：hover 先、focus 次、active 后，逐级覆盖同名属性。
        if do_hover {
            overlay_pseudo(&mut n.props, "&:hover");
        }
        if do_focus {
            overlay_pseudo(&mut n.props, "&:focus");
        }
        if do_active {
            overlay_pseudo(&mut n.props, "&:active");
        }
        // 禁用态优先级最高：盖过 hover/focus/active 的覆盖结果。
        if do_disabled {
            overlay_pseudo(&mut n.props, "&:disabled");
        }
        for c in &mut n.children {
            walk(c, hovered, active, focused);
        }
    }
    walk(root, hovered, active, focused)
}

// ---------- transition 插值引擎 ----------

/// 可插值属性的一类值。四类分别走不同的插值/序列化路径。
#[derive(Clone, Debug, PartialEq)]
enum AnimValue {
    Number(f32),
    /// (r,g,b,a)，逐通道线性插值（含 alpha）。
    Color((u8, u8, u8, u8)),
    /// transform 三个分量（translate_x, translate_y, scale）逐分量插值。
    Transform(Transform),
}

impl AnimValue {
    /// 按属性名与原始字符串解析值。返回 None 表示该属性不可动画/值非法。
    fn parse_key(property: &str, raw: &str) -> Option<Self> {
        if is_color_prop(property) {
            return parse_color_rgba(raw).map(Self::Color);
        }
        if property.eq_ignore_ascii_case("transform") {
            return Some(Self::Transform(parse_transform(raw)));
        }
        parse_px(raw).map(Self::Number)
    }

    /// 按属性名与 props 解析目标值。返回 None 表示该属性不可动画/值非法。
    fn parse(property: &str, props: &HashMap<String, String>) -> Option<Self> {
        let raw = props.get(property)?.as_str();
        Self::parse_key(property, raw)
    }

    /// 线性插值（t 已经过缓动）。
    fn lerp(&self, to: &Self, t: f32) -> Self {
        match (self, to) {
            (Self::Number(a), Self::Number(b)) => Self::Number(a + (b - a) * t),
            (Self::Color((ar, ag, ab, aa)), Self::Color((br, bg, bb, ba))) => {
                let ch = |a: u8, b: u8| -> u8 {
                    let v = a as f32 + (b as f32 - a as f32) * t;
                    v.round().clamp(0.0, 255.0) as u8
                };
                Self::Color((ch(*ar, *br), ch(*ag, *bg), ch(*ab, *bb), ch(*aa, *ba)))
            }
            (Self::Transform(a), Self::Transform(b)) => Self::Transform(Transform {
                translate_x: a.translate_x + (b.translate_x - a.translate_x) * t,
                translate_y: a.translate_y + (b.translate_y - a.translate_y) * t,
                scale: a.scale + (b.scale - a.scale) * t,
                scale_x: a.scale_x + (b.scale_x - a.scale_x) * t,
                scale_y: a.scale_y + (b.scale_y - a.scale_y) * t,
                rotate: a.rotate + (b.rotate - a.rotate) * t,
            }),
            _ => self.clone(), // 类型不一致（不该发生）：保守保持起点
        }
    }

    /// 序列化回 props 字符串；下游 parse_style / parse_px / parse_color_rgba 能再解析。
    /// 颜色用 #rrggbbaa 十六进制——避免 rgba() 中 alpha=1 被误判为 0..1 浮点（→255）。
    fn to_prop(&self) -> String {
        match self {
            Self::Number(v) => format!("{:.3}", v),
            Self::Color((r, g, b, a)) => format!("#{:02x}{:02x}{:02x}{:02x}", r, g, b, a),
            Self::Transform(t) => format!(
                "translate({:.3}px, {:.3}px) rotate({:.3}deg) scale({:.3}) scaleX({:.3}) scaleY({:.3})",
                t.translate_x, t.translate_y, t.rotate, t.scale, t.scale_x, t.scale_y
            ),
        }
    }
}

/// 颜色属性集合（与 docs/STYLE.md §3 一致：color/bg/background/border）。
fn is_color_prop(property: &str) -> bool {
    matches!(
        property.to_ascii_lowercase().as_str(),
        "color" | "bg" | "background" | "border" | "border-color" | "shadow-color"
    )
}

/// `all` 展开时要枚举的可动画属性。只含 parse_style 真正消费、且可插值的属性，
/// 避免把 transition/事件等非样式键当成动画目标。
const ANIMATABLE_PROPS: &[&str] = &[
    "opacity",
    "width",
    "height",
    "font-size",
    "padding",
    "margin",
    "gap",
    "row-gap",
    "column-gap",
    "border-radius",
    "border-width",
    "top",
    "right",
    "bottom",
    "left",
    "min-width",
    "max-width",
    "min-height",
    "max-height",
    "flex-grow",
    "flex-shrink",
    "z-index",
    "line-height",
    "letter-spacing",
    "scroll-top",
    "scroll-left",
    "color",
    "bg",
    "background",
    "border",
    "transform",
];

/// 动画引擎产出的合成事件（transition*/animation* 族），由宿主每帧 take 后
/// 经 protocol::InputEvent 回投 Go，最终由 scene.DispatchBubble 派发到业务 handler。
/// node_id 用场景节点的稳定 id（GRX3 下为 nid 十进制，与 NodeID.String 同口径）。
#[derive(Clone, Debug, PartialEq)]
pub struct AnimEvent {
    /// 协议 kind："transition" / "animation"
    pub kind: &'static str,
    /// JSX 原样事件名，如 "onTransitionStart" / "onAnimationEnd"
    pub native: &'static str,
    /// 目标节点 id（十进制 nid 或 GRX1 字符串 id）
    pub node_id: String,
    /// transition 的属性名（propertyName）；animation 事件留空
    pub property: String,
    /// animation 名；transition 事件留空
    pub name: String,
    /// 已运行秒数（elapsedTime）
    pub elapsed: f32,
    /// 伪元素（一般为空）
    pub pseudo: String,
}

/// 正在进行的单属性动画。
#[derive(Clone, Debug)]
struct Anim {
    from: AnimValue,
    to: AnimValue,
    start_ms: u128,
    duration: f32,
    delay: f32,
    easing: Easing,
    /// 物理弹簧运动状态（Some 时走 Core 统一解析解，可打断、速度连续）。
    /// from/to 是归一化的 0→1 标量进度（各属性通道据此插值）。
    spring: Option<crate::spring::SpringMotion>,
    /// 所属节点 id（用于结束事件定位）
    node_id: String,
    /// 过渡属性名（用于结束事件的 propertyName）
    property: String,
}

/// 每个节点每个属性的动画状态。key = (node_id, property)。
type AnimMap = HashMap<(String, String), Anim>;

/// 动画引擎：渲染时用「目标 props vs 上次目标」检测变化并推进插值，
/// 返回一棵 props 被覆盖成当前插值值的临时场景树供本帧布局/绘制。
/// 覆盖是浅拷贝（只克隆变化节点的 props），不污染常驻镜像树。
pub struct Animator {
    anims: AnimMap,
    targets: HashMap<(String, String), AnimValue>,
    now_ms: u128,
    /// 本帧 apply 看到的活跃声明式动画（周期动画无外部事件唤醒，据此维持重绘）。
    has_animation: bool,
    /// 本帧正在动画的节点 nid 集合（供 Inspector 重绘闪烁标记动画节点）。
    /// 每帧 apply 重置；transition 与声明式 animation 都会写入。
    active_nids: std::collections::HashSet<u64>,
    /// 累积的动画事件（transition*/animation* 族），宿主每帧 take 后回投 Go。
    /// 用 Vec 保证同帧多节点事件的顺序稳定。
    events: Vec<AnimEvent>,
    /// 声明式 animation 的活跃 tracking：key=(nid, anim 名缩写) → 是否已发过 start。
    /// 用于在首次采样到声明式动画时发 onAnimationStart、有限次数跑完时发 onAnimationEnd。
    anim_started: std::collections::HashSet<String>,
}

impl Animator {
    pub fn new() -> Self {
        Self {
            anims: AnimMap::new(),
            targets: HashMap::new(),
            now_ms: 0,
            has_animation: false,
            active_nids: std::collections::HashSet::new(),
            events: Vec::new(),
            anim_started: std::collections::HashSet::new(),
        }
    }

    /// 取走本帧累积的动画事件（transition*/animation* 族）。取后清空，避免重复回投。
    pub fn take_events(&mut self) -> Vec<AnimEvent> {
        std::mem::take(&mut self.events)
    }

    /// 本帧正在动画的节点 nid（Inspector 重绘闪烁只读此集合）。
    pub fn active_nids(&self) -> &std::collections::HashSet<u64> {
        &self.active_nids
    }

    pub fn set_now(&mut self, now_ms: u128) {
        self.now_ms = now_ms;
    }

    /// 是否仍有进行中的动画。无变化帧可据此决定是否需要继续重绘。
    pub fn is_active(&self) -> bool {
        !self.anims.is_empty()
    }

    /// 本帧是否采样到活跃的声明式动画（如 blink），供宿主持续重绘。
    pub fn has_active_animation(&self) -> bool {
        self.has_animation
    }

    /// 场景节点 → 事件目标 id：GRX1 用字符串 id，GRX3（id 空）用 nid 十进制，
    /// 与 Go 侧 NodeID.String() / 宿主 dispatcher 的 root.ID.String() 同口径。
    fn event_node_id(n: &SceneNode) -> String {
        if n.id.is_empty() {
            n.nid.to_string()
        } else {
            n.id.clone()
        }
    }

    /// 返回当前插值值（若动画已结束则返回 to 并移除动画）。
    /// delay 期间固定在 from；delay 结束后按 (elapsed-delay)/duration 推进。
    /// 动画真正跑完（active>=duration）时产出 onTransitionEnd 事件。
    fn sample(&mut self, key: &(String, String)) -> Option<AnimValue> {
        let now = self.now_ms;
        let a = self.anims.get(key)?.clone();

        // 物理弹簧分支：由 SpringMotion 的 settled 决定结束，进度 t 可越界（过冲）。
        if let Some(motion) = a.spring {
            let (t, _, settled) = motion.sample(now as f64 / 1000.0);
            if settled {
                let to = a.to.clone();
                self.anims.remove(key);
                if a.from != a.to {
                    self.events.push(AnimEvent {
                        kind: "transition",
                        native: "onTransitionEnd",
                        node_id: a.node_id.clone(),
                        property: a.property.clone(),
                        name: String::new(),
                        elapsed: (now.saturating_sub(a.start_ms)) as f32 / 1000.0,
                        pseudo: String::new(),
                    });
                }
                return Some(to);
            }
            return Some(a.from.lerp(&a.to, t));
        }

        let elapsed = now.saturating_sub(a.start_ms) as f32;
        let active = elapsed - a.delay;
        if active >= a.duration {
            let to = a.to.clone();
            self.anims.remove(key);
            // from==to 的"虚假动画"（首帧 prev=None 建立）无视觉变化，CSS 下
            // 不会触发 transitionend——只给真正插值的动画发结束事件，保持 start/end 配对。
            if a.from != a.to {
                self.events.push(AnimEvent {
                    kind: "transition",
                    native: "onTransitionEnd",
                    node_id: a.node_id.clone(),
                    property: a.property.clone(),
                    name: String::new(),
                    elapsed: (a.duration + a.delay) / 1000.0,
                    pseudo: String::new(),
                });
            }
            Some(to)
        } else if active < 0.0 {
            Some(a.from.clone()) // 延迟阶段：停在起点
        } else {
            let t = easing_value(a.easing, active / a.duration);
            Some(a.from.lerp(&a.to, t))
        }
    }

    /// 对整棵树应用动画覆盖，返回本帧要用的树副本。
    pub fn apply(&mut self, root: &SceneNode) -> SceneNode {
        self.has_animation = false; // 每帧重置，记录本帧看到的周期动画
        self.active_nids.clear(); // 每帧重置，记录本帧正在动画的节点
        let mut out = root.clone();
        self.apply_node(root, &mut out);
        out
    }

    /// 对单个 transition 项启动/推进动画。property 已经过 all 展开。
    fn animate_property(
        &mut self,
        src: &SceneNode,
        dst: &mut SceneNode,
        property: &str,
        tr: &TransitionItem,
    ) {
        let Some(target) = AnimValue::parse(property, &src.props) else {
            return;
        };
        // 动画状态 key：字符串 id 优先（GRX1/测试），GRX3 下 id 恒为空串、
        // 身份在 nid——若不兜底，同帧内所有带 transition 的节点共享 ("","bg")
        // 类 key，互相重启动画且采样永远停在 t≈0（实测踩坑：Segmented/Tabs
        // 选中项的动态 bg/color 全部被未选中项的起点值覆盖）。
        let node_key = if src.id.is_empty() {
            format!("\u{0}{}", src.nid)
        } else {
            src.id.clone()
        };
        let key = (node_key, property.to_string());
        let prev = self.targets.get(&key).cloned();
        let had_prev = prev.is_some(); // prev 后续被 move 进 .or()，先留存布尔
        if prev.as_ref() != Some(&target) {
            // 目标变化：从「当前插值值」起新动画，平滑衔接中途改向。
            let from = self.sample(&key).or(prev).unwrap_or_else(|| target.clone());
            // spring：初始化物理运动（0→1 进度），打断时从旧运动取当前速度续接。
            let spring = tr.spring.map(|spec| {
                let now_s = self.now_ms as f64 / 1000.0;
                let v0 = self
                    .anims
                    .get(&key)
                    .and_then(|a| a.spring)
                    .map(|m| m.sample(now_s).1)
                    .unwrap_or(0.0);
                crate::spring::SpringMotion::new(spec, 0.0, 1.0, v0, now_s)
            });
            self.anims.insert(
                key.clone(),
                Anim {
                    from,
                    to: target.clone(),
                    start_ms: self.now_ms,
                    duration: tr.duration,
                    delay: tr.delay,
                    easing: tr.easing,
                    spring,
                    node_id: Self::event_node_id(src),
                    property: property.to_string(),
                },
            );
            // 目标真正变化才发 onTransitionStart（首帧 prev=None 从 target 起、无动画不发）。
            if had_prev {
                self.events.push(AnimEvent {
                    kind: "transition",
                    native: "onTransitionStart",
                    node_id: Self::event_node_id(src),
                    property: property.to_string(),
                    name: String::new(),
                    elapsed: tr.delay / 1000.0,
                    pseudo: String::new(),
                });
            }
            self.targets.insert(key.clone(), target);
        }
        if let Some(v) = self.sample(&key) {
            dst.props.insert(property.to_string(), v.to_prop());
            self.active_nids.insert(src.nid); // transition 动画进行中 → 重绘闪烁
        }
    }

    fn apply_node(&mut self, src: &SceneNode, dst: &mut SceneNode) {
        // 声明式 animation（周期动画）：按绝对时钟采样 opacity 写进临时树，优先级
        // 高于 transition（对齐 CSS animation > transition）。覆盖值随时间变化，
        // needs_continuous_redraw 据此维持重绘。
        if let Some(spec) = animation_from_props(src) {
            self.has_animation = true;
            self.active_nids.insert(src.nid); // 声明式动画节点 → 重绘闪烁
            let node_id = Self::event_node_id(src);
            let anim_name = src
                .props
                .get("animation")
                .and_then(|s| s.split_whitespace().next())
                .unwrap_or("custom")
                .to_string();
            let track_key = format!("{}\u{0}{}", node_id, anim_name);
            let finished = spec.iterations > 0
                && (self.now_ms as i64) >= spec.duration_ms * spec.iterations;
            if finished {
                // 有限次数动画跑完：只发一次 onAnimationEnd，并从 tracking 移除以便复用。
                if self.anim_started.remove(&track_key) {
                    self.events.push(AnimEvent {
                        kind: "animation",
                        native: "onAnimationEnd",
                        node_id: node_id.clone(),
                        property: String::new(),
                        name: anim_name.clone(),
                        elapsed: spec.duration_ms as f32 * spec.iterations as f32 / 1000.0,
                        pseudo: String::new(),
                    });
                }
            } else {
                // 首次采样到活跃动画 → onAnimationStart（elapsed 取当前相位）。
                if self.anim_started.insert(track_key) {
                    let phase = if spec.duration_ms > 0 {
                        ((self.now_ms as i64) % spec.duration_ms) as f32 / 1000.0
                    } else {
                        0.0
                    };
                    self.events.push(AnimEvent {
                        kind: "animation",
                        native: "onAnimationStart",
                        node_id: node_id.clone(),
                        property: String::new(),
                        name: anim_name.clone(),
                        elapsed: phase,
                        pseudo: String::new(),
                    });
                }
                if !spec.keyframes.is_empty() {
                    // 自定义关键帧：逐属性采样写回临时树（优先级仍高于 transition）。
                    for (prop, val) in spec.sample_keyframes(self.now_ms as i64) {
                        dst.props.insert(prop, val);
                    }
                } else if let Some(op) = spec.sample_blink(self.now_ms as i64) {
                    dst.props.insert("opacity".into(), format!("{:.3}", op));
                }
            }
        }
        // 收集该节点的 transition 声明。
        let trs = parse_transition(
            src.props
                .get("transition")
                .map(|s| s.as_str())
                .unwrap_or(""),
        );
        for tr in &trs {
            if tr.property == "all" {
                // all 展开为节点上实际存在且可动画的属性，各自套用同一时长/缓动。
                for &p in ANIMATABLE_PROPS {
                    if src.props.contains_key(p) {
                        self.animate_property(src, dst, p, tr);
                    }
                }
            } else {
                self.animate_property(src, dst, &tr.property, tr);
            }
        }
        for (i, c) in src.children.iter().enumerate() {
            self.apply_node(c, &mut dst.children[i]);
        }
    }
}

/// 把 CSS opacity 的组语义应用到整棵子树：每个节点的有效 alpha =
/// 祖先累积 alpha × 自身 opacity。结果写回临时树的 props["opacity"]，
/// 使下游 parse_style / emit 的 shape、text alpha 全部按组透明度绘制。
///
/// 与 Skia 端 applyGroupOpacity 同构。输入应是被 Animator / pseudo-state
/// 处理过的临时树（clone），本函数只改临时树、不污染常驻镜像树。
///
/// 调用方须在布局/绘制之前调用：opacity 影响绘制 alpha，但不影响布局尺寸。
pub fn apply_group_opacity(root: &mut SceneNode) {
    fn walk(n: &mut SceneNode, parent_alpha: f32) {
        let self_opacity = prop(n, "opacity")
            .and_then(num)
            .map(|v| v.clamp(0.0, 1.0))
            .unwrap_or(1.0);
        let effective = (parent_alpha * self_opacity).clamp(0.0, 1.0);
        n.props.insert("opacity".to_string(), format!("{:.4}", effective));
        for c in &mut n.children {
            walk(c, effective);
        }
    }
    walk(root, 1.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binprotocol::NodeType;

    fn node(props: &[(&str, &str)]) -> SceneNode {
        let mut p = HashMap::new();
        for (k, v) in props {
            p.insert(k.to_string(), v.to_string());
        }
        SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "n1".into(),
            text: String::new(),
            nid: 1010,
            props: p,
            events: vec![],
            children: vec![],
        }
    }

    /// CSS opacity 组语义：祖先 opacity 乘进整棵子树，而非只作用于节点自身。
    #[test]
    fn group_opacity_propagates_to_subtree() {
        let mut root = node(&[("opacity", "0.5")]);
        let mut child = node(&[]); // 自身无 opacity
        let grand = node(&[("bg", "#ff0000")]);
        child.children.push(grand);
        root.children.push(child);
        apply_group_opacity(&mut root);
        let ca: f32 = root.props["opacity"].parse().unwrap();
        let cb: f32 = root.children[0].props["opacity"].parse().unwrap();
        let cg: f32 = root.children[0].children[0].props["opacity"].parse().unwrap();
        assert!((ca - 0.5).abs() < 0.001, "根 alpha={}", ca);
        assert!((cb - 0.5).abs() < 0.001, "子节点应继承 0.5, got {}", cb);
        assert!((cg - 0.5).abs() < 0.001, "孙节点应继承 0.5, got {}", cg);
    }

    /// 多层祖先 opacity 相乘：0.5 × 0.4 = 0.2。
    #[test]
    fn group_opacity_multiplies_chain() {
        let mut root = node(&[("opacity", "0.5")]);
        let mut child = node(&[("opacity", "0.4")]);
        let grand = node(&[]);
        child.children.push(grand);
        root.children.push(child);
        apply_group_opacity(&mut root);
        let cb: f32 = root.children[0].props["opacity"].parse().unwrap();
        let cg: f32 = root.children[0].children[0].props["opacity"].parse().unwrap();
        assert!((cb - 0.2).abs() < 0.001, "子 alpha=0.5×0.4, got {}", cb);
        assert!((cg - 0.2).abs() < 0.001, "孙 alpha 继承 0.2, got {}", cg);
    }

    /// 祖先不透明时，节点自身 opacity（caret blink 依赖）仍原样生效。
    #[test]
    fn group_opacity_preserves_own_when_ancestors_opaque() {
        let mut root = node(&[]);
        let child = node(&[("opacity", "0.25")]);
        root.children.push(child);
        apply_group_opacity(&mut root);
        let ra: f32 = root.props["opacity"].parse().unwrap();
        let ca: f32 = root.children[0].props["opacity"].parse().unwrap();
        assert!((ra - 1.0).abs() < 0.001, "无 opacity 的祖先应为 1, got {}", ra);
        assert!((ca - 0.25).abs() < 0.001, "自身 alpha 应保留, got {}", ca);
    }

    #[test]
    fn apply_pseudo_state_overlays_hover_focus_active() {
        let mut n = node(&[]);
        n.id = "btn".into();
        n.props.insert("bg".into(), "#fff".into());
        n.props
            .insert("&:hover".into(), r##"{"bg":"#eee","color":"#333"}"##.into());
        n.props
            .insert("&:focus".into(), r##"{"border":"#00f"}"##.into());
        n.props
            .insert("&:active".into(), r##"{"bg":"#ddd"}"##.into());
        let mut child = node(&[]);
        child.id = "label".into();
        child.props.insert("bg".into(), "#000".into());
        n.children.push(child);

        // 无命中：原样
        let plain = apply_pseudo_state(&n, None, None, None);
        assert_eq!(plain.props["bg"], "#fff");
        assert!(!plain.props.contains_key("color"));

        // hover：子表覆盖 bg + 新增 color
        let hov = apply_pseudo_state(&n, Some("btn"), None, None);
        assert_eq!(hov.props["bg"], "#eee");
        assert_eq!(hov.props["color"], "#333");
        assert_eq!(hov.children[0].props["bg"], "#000", "未命中子节点不受影响");

        // focus：只套 focus 子表
        let foc = apply_pseudo_state(&n, None, None, Some("btn"));
        assert_eq!(foc.props["bg"], "#fff", "focus 未声明 bg 应保留基础值");
        assert_eq!(foc.props["border"], "#00f", "focus 子表新增 border");

        // hover + focus + active：active 覆盖同名 bg，focus 的非冲突属性保留
        let act = apply_pseudo_state(&n, Some("btn"), Some("btn"), Some("btn"));
        assert_eq!(act.props["bg"], "#ddd");
        assert_eq!(act.props["color"], "#333", "hover 的非冲突属性保留");
        assert_eq!(act.props["border"], "#00f", "focus 的非冲突属性保留");

        // 原树不被污染
        assert_eq!(n.props["bg"], "#fff");
    }

    #[test]
    fn apply_pseudo_state_disabled_overrides_and_is_idempotent() {
        let mut n = node(&[]);
        n.id = "btn".into();
        n.props.insert("bg".into(), "#3b82f6".into());
        n.props.insert("disabled".into(), "true".into());
        n.props
            .insert("&:hover".into(), r##"{"bg":"#2563eb"}"##.into());
        n.props
            .insert("&:active".into(), r##"{"bg":"#1d4ed8"}"##.into());
        n.props
            .insert("&:focus".into(), r##"{"bg":"#60a5fa"}"##.into());
        n.props.insert(
            "&:disabled".into(),
            r##"{"bg":"#9ca3af","opacity":"0.6"}"##.into(),
        );

        // 禁用是节点自身属性，无外部载体也应生效，且盖过任何交互态。
        let dis = apply_pseudo_state(&n, Some("btn"), Some("btn"), Some("btn"));
        assert_eq!(
            dis.props["bg"], "#9ca3af",
            "disabled 应盖过 hover/focus/active"
        );
        assert_eq!(dis.props["opacity"], "0.6", "disabled 子表新增属性");

        // 字符串 "1" 同样识别为禁用。
        n.props.insert("disabled".into(), "1".into());
        let dis1 = apply_pseudo_state(&n, None, None, None);
        assert_eq!(dis1.props["bg"], "#9ca3af");

        // "false" / 缺省不禁用：交互态正常生效。
        n.props.insert("disabled".into(), "false".into());
        let en = apply_pseudo_state(&n, Some("btn"), None, None);
        assert_eq!(en.props["bg"], "#2563eb", "启用时 hover 正常生效");

        n.props.remove("disabled");
        let en2 = apply_pseudo_state(&n, None, None, None);
        assert_eq!(en2.props["bg"], "#3b82f6", "无 disabled 键时为基础值");
    }

    #[test]
    fn parse_position_inset_and_overflow() {
        let n = node(&[
            ("position", "absolute"),
            ("top", "10"),
            ("left", "20px"),
            ("right", "auto"),
            ("overflow", "scroll"),
            ("scroll-top", "42"),
        ]);
        let s = parse_style(&n);
        assert_eq!(s.position, Position::Absolute);
        assert_eq!(s.inset[0], 10.0);
        assert_eq!(s.inset[3], 20.0);
        assert!(s.inset[1].is_nan());
        assert_eq!(s.overflow, Overflow::Scroll);
        assert_eq!(s.scroll_top, 42.0);
    }

    #[test]
    fn parse_overflow_xy_and_merge() {
        use super::{merge_overflow, parse_overflow_value, Overflow};
        // shorthand 设两轴。
        let n = node(&[("overflow", "scroll")]);
        assert_eq!(parse_style(&n).overflow, Overflow::Scroll);
        // overflow-x 单独设置：与默认 visible 合并 → 裁剪生效。
        let n = node(&[("overflow-x", "auto")]);
        assert_eq!(parse_style(&n).overflow, Overflow::Auto);
        // shorthand + 逐轴覆盖：shorthand=scroll，x=hidden → 仍裁剪。
        let n = node(&[("overflow", "scroll"), ("overflow-x", "hidden")]);
        assert_eq!(parse_style(&n).overflow, Overflow::Hidden);
        // 合并规则：一轴 visible、另一轴非 visible → 取非 visible（CSS visible→auto）。
        assert_eq!(merge_overflow(Overflow::Visible, Overflow::Hidden), Overflow::Hidden);
        assert!(!merge_overflow(Overflow::Visible, Overflow::Visible).clips_any());
        assert!(parse_overflow_value("hidden").clips_any());
        assert!(!parse_overflow_value("visible").clips_any());
        // overflow:clip 裁剪但非滚动容器（对齐 CSS：clip 不创建 scroll container）。
        let n = node(&[("overflow", "clip")]);
        assert_eq!(parse_style(&n).overflow, Overflow::Clip);
        assert!(parse_overflow_value("clip").clips_any());
        assert!(!Overflow::Clip.scrollable());
        assert!(Overflow::Hidden.scrollable());
        assert!(Overflow::Auto.scrollable());
        assert!(Overflow::Scroll.scrollable());
        assert!(!Overflow::Visible.scrollable());
        // 滚动条绘制条件：hidden 虽是滚动容器（脚本可滚），但绝不画滚动条。
        assert!(!Overflow::Hidden.shows_scrollbar());
        assert!(!Overflow::Clip.shows_scrollbar());
        assert!(!Overflow::Visible.shows_scrollbar());
        assert!(Overflow::Auto.shows_scrollbar());
        assert!(Overflow::Scroll.shows_scrollbar());
    }

    #[test]
    fn parse_transform_rotate() {
        // RN Animated.Image 排序箭头翻转：rotate(180deg)。
        assert_eq!(parse_transform("rotate(180deg)").rotate, 180.0);
        assert_eq!(parse_transform("rotate(90)").rotate, 90.0);
        assert_eq!(parse_transform("rotate(-45deg)").rotate, -45.0);
        let rad = parse_transform("rotate(3.14159rad)").rotate;
        assert!((rad - 180.0).abs() < 1.0, "rad -> deg = {}", rad);
        let turn = parse_transform("rotate(0.5turn)").rotate;
        assert!((turn - 180.0).abs() < 1.0, "turn -> deg = {}", turn);
        let combo = parse_transform("translate(4px, 5px) rotate(90deg) scale(1.5)");
        assert_eq!(combo.rotate, 90.0);
        assert_eq!(combo.translate_x, 4.0);
        assert_eq!(combo.translate_y, 5.0);
        assert_eq!(combo.scale, 1.5);
    }

    #[test]
    fn parse_transform_scale_xy() {
        let t = parse_transform("scaleX(2) scaleY(0.5)");
        assert_eq!(t.scale_x, 2.0);
        assert_eq!(t.scale_y, 0.5);
        assert_eq!(t.scale, 1.0);
        // RN 水平镜像 scaleX:-1（负值必须保留，不能当作非法丢弃）。
        let m = parse_transform("scaleX(-1.2) scaleY(0.7)");
        assert_eq!(m.scale_x, -1.2, "负 scaleX 应被解析保留");
        assert_eq!(m.scale_y, 0.7);
        // CSS scale(sx,sy) 双参数。
        let c = parse_transform("scale(1.5, 0.75)");
        assert_eq!(c.scale, 1.5);
        assert!((c.scale_y - 0.5).abs() < 1e-6);
    }

    #[test]
    fn parse_transform_shadow_transition() {
        let n = node(&[
            ("transform", "translate(10px, -4px) scale(1.5)"),
            ("box-shadow", "0 4px 12px 2px rgba(0,0,0,0.35)"),
            ("transition", "opacity 300ms ease-in-out"),
        ]);
        let s = parse_style(&n);
        assert_eq!(s.transform.translate_x, 10.0);
        assert_eq!(s.transform.translate_y, -4.0);
        assert_eq!(s.transform.scale, 1.5);
        let sh = s.shadow.unwrap();
        assert_eq!(sh.offset_y, 4.0);
        assert_eq!(sh.blur, 12.0);
        assert_eq!(sh.spread, 2.0);
        assert_eq!(s.transition.len(), 1);
        assert_eq!(s.transition[0].duration, 300.0);
        assert_eq!(s.transition[0].easing, Easing::EaseInOut);
    }

    #[test]
    fn easing_curve_matches_web_standard() {
        // 标准 CSS cubic-bezier 曲线，数值由浏览器同款求解器算出。
        // linear
        assert!((easing_value(Easing::Linear, 0.25) - 0.25).abs() < 0.001);
        assert!((easing_value(Easing::Linear, 0.5) - 0.5).abs() < 0.001);
        // ease = cubic-bezier(.25,.1,.25,1)
        assert!((easing_value(Easing::Ease, 0.25) - 0.40851).abs() < 0.005);
        assert!((easing_value(Easing::Ease, 0.5) - 0.80240).abs() < 0.005);
        assert!((easing_value(Easing::Ease, 0.75) - 0.96046).abs() < 0.005);
        // ease-in = cubic-bezier(.42,0,1,1)
        assert!((easing_value(Easing::EaseIn, 0.25) - 0.09346).abs() < 0.005);
        assert!((easing_value(Easing::EaseIn, 0.5) - 0.31536).abs() < 0.005);
        assert!((easing_value(Easing::EaseIn, 0.75) - 0.62186).abs() < 0.005);
        // ease-out = cubic-bezier(0,0,.58,1)
        assert!((easing_value(Easing::EaseOut, 0.25) - 0.37814).abs() < 0.005);
        assert!((easing_value(Easing::EaseOut, 0.5) - 0.68464).abs() < 0.005);
        assert!((easing_value(Easing::EaseOut, 0.75) - 0.90654).abs() < 0.005);
        // ease-in-out = cubic-bezier(.42,0,.58,1)（对称）
        assert!((easing_value(Easing::EaseInOut, 0.25) - 0.12916).abs() < 0.005);
        assert!((easing_value(Easing::EaseInOut, 0.5) - 0.5).abs() < 0.005);
        assert!((easing_value(Easing::EaseInOut, 0.75) - 0.87084).abs() < 0.005);
        // 端点
        assert_eq!(easing_value(Easing::Ease, 0.0), 0.0);
        assert_eq!(easing_value(Easing::Ease, 1.0), 1.0);
        // 超出区间钳制
        assert_eq!(easing_value(Easing::Ease, -0.5), 0.0);
        assert_eq!(easing_value(Easing::Ease, 1.5), 1.0);
    }

    #[test]
    fn easing_custom_cubic_bezier() {
        // 自定义曲线与 Web cubic-bezier() 一致；x 越界钳到 0..1（与浏览器一致）。
        let ease_in = Easing::CubicBezier(0.42, 0.0, 1.0, 1.0);
        assert!((easing_value(ease_in, 0.5) - 0.31536).abs() < 0.005);
        // y 允许过冲（back）
        let back = Easing::CubicBezier(0.34, 1.56, 0.64, 1.0);
        assert!(easing_value(back, 0.5) > 1.0, "back 曲线中段应过冲 >1");
        assert_eq!(easing_value(back, 1.0), 1.0, "端点仍为 1");
        // 直接构造越界的 x 控制点也应稳定、不 panic、输出有限。
        let clamped = Easing::CubicBezier(-1.0, 0.0, 2.0, 1.0);
        for i in 0..=10 {
            let v = easing_value(clamped, i as f32 / 10.0);
            assert!(v.is_finite(), "越界控制点输出应有限");
        }
    }

    #[test]
    fn parse_transition_cubic_bezier_and_delay() {
        let items = parse_transition(
            "opacity 300ms cubic-bezier(0.4, 0, 0.2, 1) 100ms, transform 0.2s ease-in 50ms",
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].property, "opacity");
        assert_eq!(items[0].duration, 300.0);
        assert_eq!(items[0].delay, 100.0);
        assert_eq!(items[0].easing, Easing::CubicBezier(0.4, 0.0, 0.2, 1.0));
        assert_eq!(items[1].property, "transform");
        assert_eq!(items[1].duration, 200.0);
        assert_eq!(items[1].delay, 50.0);
        assert_eq!(items[1].easing, Easing::EaseIn);
    }

    #[test]
    fn parse_transition_cubic_bezier_ignores_internal_commas() {
        let items = parse_transition("width 1s cubic-bezier(0.1, 0.9, 0.2, 1)");
        assert_eq!(items.len(), 1, "括号内逗号不应切出多条 transition");
        assert_eq!(items[0].easing, Easing::CubicBezier(0.1, 0.9, 0.2, 1.0));
    }

    #[test]
    fn parse_transition_spring_preset_press_feedback() {
        // Apple 按压反馈：widgets.button 的 transition 串含 transform spring(snappy)。
        let items = parse_transition("bg 160ms ease, border 160ms ease, transform spring(snappy)");
        assert_eq!(items.len(), 3, "spring 段不应吞掉前面的逗号分段");
        let tr = &items[2];
        assert_eq!(tr.property, "transform");
        assert!(tr.spring.is_some(), "spring(snappy) 应解析为物理弹簧参数");
        let sp = tr.spring.unwrap();
        assert_eq!(sp.stiffness, 225.0);
        assert_eq!(sp.damping, 21.0);
    }

    /// 原地版与主版语义等价：对同一棵树，四种交互态组合下 props 完全一致，
    /// 且原地版不改动常驻树以外的东西（传入的即一次性树）。
    #[test]
    fn pseudo_inplace_matches_clone_version() {
        let mut n = node(&[("bg", "#fff"), ("color", "#000")]);
        n.props
            .insert("&:hover".into(), r##"{"bg":"#eee","x":"1"}"##.into());
        n.props
            .insert("&:focus".into(), r##"{"color":"#00f"}"##.into());
        n.props
            .insert("&:active".into(), r##"{"bg":"#ddd"}"##.into());
        n.props
            .insert("&:disabled".into(), r##"{"bg":"#999"}"##.into());
        n.props.insert("disabled".into(), "true".into());
        let mut child = node(&[("bg", "#111")]);
        child
            .props
            .insert("&:hover".into(), r##"{"bg":"#222"}"##.into());
        n.children.push(child);

        for (h, a, f) in [
            (None, None, None),
            (Some("n1"), None, None),
            (None, Some("n1"), Some("n1")),
            (Some("n1"), Some("n1"), Some("n1")),
        ] {
            let clone_ver = apply_pseudo_state(&n, h, a, f);
            let mut inplace_ver = n.clone();
            apply_pseudo_state_inplace(&mut inplace_ver, h, a, f);
            assert_eq!(
                clone_ver.props, inplace_ver.props,
                "根 props 不一致 (h={h:?},a={a:?},f={f:?})"
            );
            assert_eq!(
                clone_ver.children[0].props, inplace_ver.children[0].props,
                "子 props 不一致 (h={h:?},a={a:?},f={f:?})"
            );
        }
        // 源树未被原地版污染
        assert_eq!(n.props["bg"], "#fff");
        assert_eq!(n.children[0].props["bg"], "#111");
    }

    /// 缓存命中必须与直解结果一致；不同串不得串味。
    #[test]
    fn transition_cache_matches_uncached_and_is_keyed_by_content() {
        for s in [
            "opacity 300ms ease-in 50ms, transform 0.2s ease-out",
            "width 1s cubic-bezier(0.4, 0, 0.2, 1)",
            "none",
            "",
            "color 500ms linear",
        ] {
            let cached = parse_transition(s);
            let raw = parse_transition_uncached(s);
            assert_eq!(cached.len(), raw.len(), "串 {s:?} 条数不一致");
            for (a, b) in cached.iter().zip(raw.iter()) {
                assert_eq!(a.property, b.property, "串 {s:?} property 不一致");
                assert_eq!(a.duration, b.duration, "串 {s:?} duration 不一致");
                assert_eq!(a.delay, b.delay, "串 {s:?} delay 不一致");
                assert_eq!(a.easing, b.easing, "串 {s:?} easing 不一致");
            }
            // 二次命中仍需一致（走缓存分支）
            let again = parse_transition(s);
            assert_eq!(again.len(), raw.len(), "串 {s:?} 二次命中不一致");
        }
    }

    /// animation 串缓存：内置 blink 与无 name 自定义简写都要与直解一致。
    #[test]
    fn animation_cache_matches_uncached() {
        for s in [
            "blink 1000ms infinite",
            "blink 500ms 3",
            "2000ms -1",
            "pulse 1s", // 未知名：None 也应被缓存且一致
            "",
        ] {
            let cached = parse_animation_spec(s);
            let raw = parse_animation(s).or_else(|| parse_custom_animation(s));
            match (cached, raw) {
                (None, None) => {}
                (Some(a), Some(b)) => {
                    assert_eq!(a.duration_ms, b.duration_ms, "串 {s:?} duration 不一致");
                    assert_eq!(a.iterations, b.iterations, "串 {s:?} iterations 不一致");
                    assert_eq!(a.keyframes.len(), b.keyframes.len());
                }
                _ => panic!("串 {s:?} 缓存命中与直解的 Some/None 不一致"),
            }
        }
    }

    #[test]
    fn parse_transition_invalid_cubic_bezier_falls_back() {
        // 非法曲线不 panic，回退到 default ease。
        let items = parse_transition("width 300ms cubic-bezier(0.1, 0.2)");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].easing, Easing::Ease);
    }

    #[test]
    fn animator_interpolates_numeric_prop() {
        let mut a = Animator::new();
        let mut n = node(&[("transition", "width 200ms linear"), ("width", "100")]);
        // 首帧：目标 100，无动画历史 → 直接 100
        a.set_now(0);
        let out = a.apply(&n);
        assert_eq!(out.props["width"], "100.000");
        // 目标改为 200 → 启动动画；t=0 → 起点 100
        n.props.insert("width".into(), "200".into());
        a.set_now(1000);
        let out = a.apply(&n);
        let v: f32 = out.props["width"].parse().unwrap();
        assert!((v - 100.0).abs() < 1.0, "t=0 应≈100, got {}", v);
        // t=100ms（中点）→ 150
        a.set_now(1100);
        let out = a.apply(&n);
        let v: f32 = out.props["width"].parse().unwrap();
        assert!((v - 150.0).abs() < 2.0, "中点应≈150, got {}", v);
        // t=200ms（结束）→ 200
        a.set_now(1200);
        let out = a.apply(&n);
        let v: f32 = out.props["width"].parse().unwrap();
        assert!((v - 200.0).abs() < 0.1, "结束应=200, got {}", v);
    }

    #[test]
    fn animator_emits_transition_start_end_events() {
        // 目标变化应发 onTransitionStart，动画跑完发 onTransitionEnd，
        // 且事件带正确的 node_id / propertyName / elapsedTime（用户要的四事件契约）。
        let mut a = Animator::new();
        let mut n = node(&[("transition", "opacity 200ms linear"), ("opacity", "0")]);
        a.set_now(0);
        a.apply(&n);
        assert!(a.take_events().is_empty(), "首帧无历史不应发事件");

        // 目标 0→1：发 onTransitionStart
        n.props.insert("opacity".into(), "1".into());
        a.set_now(1000);
        a.apply(&n);
        let evs = a.take_events();
        assert_eq!(evs.len(), 1, "目标变化发 1 个事件: {:?}", evs);
        assert_eq!(evs[0].native, "onTransitionStart");
        assert_eq!(evs[0].kind, "transition");
        assert_eq!(evs[0].property, "opacity");
        assert_eq!(evs[0].node_id, "n1");

        // 跑完：发 onTransitionEnd
        a.set_now(1200);
        a.apply(&n);
        let evs = a.take_events();
        assert_eq!(evs.len(), 1, "结束发 1 个事件: {:?}", evs);
        assert_eq!(evs[0].native, "onTransitionEnd");
        assert!((evs[0].elapsed - 0.2).abs() < 0.01, "elapsed 应=0.2s, got {}", evs[0].elapsed);
        // take 后清空
        assert!(a.take_events().is_empty());
    }

    #[test]
    fn animator_emits_animation_start_end_events() {
        // 有限次数声明式动画：首次采样发 onAnimationStart，跑完发 onAnimationEnd。
        let mut a = Animator::new();
        let n = node(&[("animation", "blink 100ms 1")]);
        a.set_now(0);
        a.apply(&n);
        let evs = a.take_events();
        assert_eq!(evs.len(), 1, "首次发 animationStart: {:?}", evs);
        assert_eq!(evs[0].native, "onAnimationStart");
        assert_eq!(evs[0].kind, "animation");
        assert_eq!(evs[0].name, "blink");
        // 未跑完：不重复发 start
        a.set_now(50);
        a.apply(&n);
        assert!(a.take_events().is_empty(), "中点不重复发事件");
        // 跑完（1 次 × 100ms）：发 animationEnd
        a.set_now(100);
        a.apply(&n);
        let evs = a.take_events();
        assert_eq!(evs.len(), 1, "跑完发 animationEnd: {:?}", evs);
        assert_eq!(evs[0].native, "onAnimationEnd");
        assert!((evs[0].elapsed - 0.1).abs() < 0.01, "elapsed 应=0.1s, got {}", evs[0].elapsed);
    }

    #[test]
    fn animator_overlay_fade_in_out_opacity() {
        // 浮层"常驻 + opacity 切换"方案的核心机制验证：节点一直在树里，
        // open 时 opacity 目标 0→1、close 时 1→0，transition 必须逐帧插值，
        // 而不是瞬间跳变。这里用组件实际声明的 "opacity 160ms ease"。
        let mut a = Animator::new();
        // 关闭态首帧：opacity=0，无历史 → 直接 0
        let mut n = node(&[
            ("gx-role", "popover"),
            ("transition", "opacity 160ms ease"),
            ("opacity", "0"),
        ]);
        n.id = "fade-popover".into();
        a.set_now(0);
        let v: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        assert!(v.abs() < 0.01, "关闭态首帧 opacity≈0, got {}", v);

        // open：目标 0→1，动画从当前 0 起。
        n.props.insert("opacity".into(), "1".into());
        a.set_now(1000);
        let v: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        assert!(v.abs() < 0.01, "open t=0 opacity≈0（起点）, got {}", v);
        // t=40ms（25%）ease ≈ 0.408；t=80ms（50%）ease = 0.8024。
        // 关键：中间帧严格落在 (0,1) 内，证明是渐变而非瞬变。
        a.set_now(1040);
        let v25: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        a.set_now(1080);
        let v50: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        assert!(v25 > 0.05 && v25 < 0.75, "open 25% 应在渐变中, got {}", v25);
        assert!(v50 > v25 && v50 < 1.0, "open 50% 应更接近 1 但未到, got {}", v50);
        a.set_now(1160);
        let v100: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        assert!((v100 - 1.0).abs() < 0.01, "open 结束 opacity=1, got {}", v100);

        // close：目标 1→0，从当前 1 起平滑回落。
        n.props.insert("opacity".into(), "0".into());
        a.set_now(2000);
        let v: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        assert!((v - 1.0).abs() < 0.01, "close t=0 opacity≈1（起点）, got {}", v);
        a.set_now(2080);
        let cv: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        assert!(cv > 0.05 && cv < 0.95, "close 50% 应在渐变中, got {}", cv);
        a.set_now(2160);
        let cv100: f32 = a.apply(&n).props["opacity"].parse().unwrap();
        assert!(cv100.abs() < 0.01, "close 结束 opacity=0, got {}", cv100);
    }

    #[test]
    fn animator_is_active_tracks_running_anims() {
        let mut a = Animator::new();
        assert!(!a.is_active(), "初始无动画");
        let n = node(&[("transition", "width 200ms linear"), ("width", "0")]);
        a.set_now(0);
        a.apply(&n);
        let mut target = node(&[("transition", "width 200ms linear"), ("width", "100")]);
        a.set_now(0);
        a.apply(&target); // 启动 0→100
        assert!(a.is_active(), "动画进行中应为 active");
        a.set_now(1000); // 超过 duration
        let _ = a.apply(&target); // sample 到期移除动画
        assert!(
            !a.is_active(),
            "动画结束后应回到 inactive（允许无变化帧跳过重算）"
        );
    }

    #[test]
    fn animator_smooth_retarget() {
        let mut a = Animator::new();
        let mut n = node(&[("transition", "width 200ms linear"), ("width", "0")]);
        a.set_now(0);
        a.apply(&n);
        n.props.insert("width".into(), "100".into());
        a.set_now(0);
        a.apply(&n); // 开始 0→100
        a.set_now(100); // 中点 ≈50
        let mid = a.apply(&n);
        let v: f32 = mid.props["width"].parse().unwrap();
        assert!((v - 50.0).abs() < 2.0, "中点≈50, got {}", v);
        // 中途改目标 200，应从当前≈50 起而非从 0
        n.props.insert("width".into(), "200".into());
        a.set_now(100);
        let out = a.apply(&n);
        let v: f32 = out.props["width"].parse().unwrap();
        assert!((v - 50.0).abs() < 3.0, "retarget 起点应≈50, got {}", v);
    }

    #[test]
    fn parse_animation_blink() {
        let s = parse_animation("blink 1.06s infinite").expect("应解析 blink");
        assert_eq!(s.duration_ms, 1060);
        assert_eq!(s.iterations, -1);
        assert!(parse_animation("blink 500ms 3").is_some());
        assert!(parse_animation("pulse 1s").is_none(), "未内置动画名应忽略");
        assert!(parse_animation("blink").is_none(), "缺时长应忽略");
    }

    #[test]
    fn animation_blink_sample_square_wave() {
        let s = parse_animation("blink 1000ms infinite").unwrap();
        assert_eq!(s.sample_blink(0), Some(1.0));
        assert_eq!(s.sample_blink(499), Some(1.0));
        assert_eq!(s.sample_blink(500), Some(0.0));
        assert_eq!(s.sample_blink(999), Some(0.0));
        assert_eq!(s.sample_blink(1000), Some(1.0));
        let finite = parse_animation("blink 1000ms 2").unwrap();
        assert!(finite.sample_blink(1999).is_some());
        assert!(finite.sample_blink(2000).is_none(), "有限次数结束后不覆盖");
    }

    #[test]
    fn animator_applies_animation_opacity() {
        let mut a = Animator::new();
        a.set_now(0);
        let mut n = node(&[("animation", "blink 1000ms infinite")]);
        n.id = "caret".into();
        let out0 = a.apply(&n);
        assert_eq!(out0.props["opacity"], "1.000");
        assert!(a.has_active_animation());

        a.set_now(600);
        let out1 = a.apply(&n);
        assert_eq!(out1.props["opacity"], "0.000");
        // 常驻树不被污染
        assert!(!n.props.contains_key("opacity"));
    }

    /// GRX3 下节点 id 恒为空串（身份走 nid）：同帧多个带 transition 的节点
    /// 不得共享动画状态——否则每个节点处理时都会「目标变化 → 重启动画」，
    /// 采样永远停在 t≈0，选中项颜色被上一个节点的起点值覆盖。
    #[test]
    fn animator_keys_by_nid_when_id_empty() {
        let mut a = Animator::new();
        // 两个节点 id 均为空串（GRX3 形态），nid 不同；bg 值不同。
        let mut sel = node(&[("transition", "bg 160ms ease"), ("bg", "#0a84ff")]);
        sel.id.clear();
        sel.nid = 11;
        let mut unsel = node(&[("transition", "bg 160ms ease"), ("bg", "#3a3a3c")]);
        unsel.id.clear();
        unsel.nid = 12;
        let mut root = node(&[]);
        root.children.push(sel);
        root.children.push(unsel);
        a.set_now(0);
        let out = a.apply(&root);
        // 首帧 t=0：各自停在自身起点，互不污染。
        assert_eq!(out.children[0].props["bg"], "#0a84ffff", "选中项应为蓝");
        assert_eq!(out.children[1].props["bg"], "#3a3a3cff", "未选中项应为灰");
    }

    #[test]
    fn animator_interpolates_color() {
        let mut a = Animator::new();
        let mut n = node(&[("transition", "bg 200ms linear"), ("bg", "#000000")]);
        n.id = "card".into();
        a.set_now(0);
        let out = a.apply(&n);
        assert_eq!(out.props["bg"], "#000000ff");
        n.props.insert("bg".into(), "#ffffff".into());
        a.set_now(1000);
        let out = a.apply(&n);
        assert_eq!(out.props["bg"], "#000000ff", "t=0 停在起点");
        a.set_now(1100);
        let out = a.apply(&n);
        assert_eq!(out.props["bg"], "#808080ff", "中点应为中灰");
        a.set_now(1200);
        let out = a.apply(&n);
        assert_eq!(out.props["bg"], "#ffffffff", "结束为白");
    }

    /// 伪状态覆盖必须先于 Animator 采样，hover 的 bg 才会走 transition 渐变。
    /// 回归：旧渲染顺序先 apply 再覆盖伪状态，hover 色直接写进最终树、绕过动画
    /// 导致瞬变。此测试复现 render.rs 的新顺序（伪状态 inplace → animator.apply）：
    /// 鼠标移入时 bg 从 base 平滑插值到 hover，而非第一帧就跳到 hover 色。
    #[test]
    fn pseudo_hover_bg_animates_via_transition() {
        let mut a = Animator::new();
        let mut n = node(&[
            ("transition", "bg 200ms linear"),
            ("bg", "#000000"),
            ("&:hover", "{\"bg\":\"#ffffff\"}"),
        ]);
        n.id = "btn".into();
        a.set_now(0);
        // 未 hover：起点黑
        let mut tree = n.clone();
        apply_pseudo_state_inplace(&mut tree, None, None, None);
        let out = a.apply(&tree);
        assert_eq!(out.props["bg"], "#000000ff");

        // 鼠标移入：伪状态覆盖成白色目标值，Animator 应逐帧插值
        a.set_now(1000);
        let mut tree = n.clone();
        apply_pseudo_state_inplace(&mut tree, Some("btn"), None, None);
        assert_eq!(tree.props["bg"], "#ffffff", "伪状态应先把 bg 覆盖为 hover 目标");
        a.apply(&tree); // 启动动画（t=0 停起点）
        a.set_now(1100);
        let out = a.apply(&tree);
        assert_eq!(out.props["bg"], "#808080ff", "中点应为中灰（渐变而非跳变）");
        a.set_now(1200);
        let out = a.apply(&tree);
        assert_eq!(out.props["bg"], "#ffffffff", "结束为 hover 白");

        // 鼠标移出：目标回黑色，渐变回去
        a.set_now(2000);
        let mut tree = n.clone();
        apply_pseudo_state_inplace(&mut tree, None, None, None);
        a.apply(&tree);
        a.set_now(2100);
        let out = a.apply(&tree);
        assert_eq!(out.props["bg"], "#808080ff", "移出中点应回到中灰");
    }

    #[test]
    fn animator_interpolates_color_alpha() {
        let mut a = Animator::new();
        let mut n = node(&[("transition", "color 200ms linear"), ("color", "#ff000000")]);
        n.id = "fade".into();
        a.set_now(0);
        a.apply(&n);
        n.props.insert("color".into(), "#ff0000ff".into());
        a.set_now(1000);
        a.apply(&n);
        a.set_now(1100);
        let out = a.apply(&n);
        assert_eq!(out.props["color"], "#ff000080", "alpha 中点约 128");
    }

    #[test]
    fn animator_interpolates_transform() {
        let mut a = Animator::new();
        let mut n = node(&[
            ("transition", "transform 200ms linear"),
            ("transform", "translate(0px, 0px) scale(1)"),
        ]);
        n.id = "box".into();
        a.set_now(0);
        a.apply(&n);
        n.props.insert(
            "transform".into(),
            "translate(100px, -40px) scale(2)".into(),
        );
        a.set_now(1000); // 在 1000 启动动画
        a.apply(&n);
        a.set_now(1100); // 中点
        let out = a.apply(&n);
        let t = parse_transform(&out.props["transform"]);
        assert!((t.translate_x - 50.0).abs() < 1.0, "tx 中点≈50");
        assert!((t.translate_y - (-20.0)).abs() < 1.0, "ty 中点≈-20");
        assert!((t.scale - 1.5).abs() < 0.01, "scale 中点≈1.5");
    }

    #[test]
    fn animator_honors_delay() {
        let mut a = Animator::new();
        let mut n = node(&[("transition", "width 200ms linear 100ms"), ("width", "0")]);
        n.id = "delayed".into();
        a.set_now(0);
        a.apply(&n);
        n.props.insert("width".into(), "100".into());
        a.set_now(1000);
        let out = a.apply(&n);
        assert_eq!(out.props["width"], "0.000", "delay 期间停在起点");
        a.set_now(1099);
        let out = a.apply(&n);
        let v: f32 = out.props["width"].parse().unwrap();
        assert!(v < 1.0, "delay 未结束仍 near 起点");
        a.set_now(1200); // delay 100 + duration 200 → 动画中点 1000+100+100
        let out = a.apply(&n);
        let v: f32 = out.props["width"].parse().unwrap();
        assert!((v - 50.0).abs() < 2.0, "delay 后中点≈50，got {}", v);
        a.set_now(1300); // delay 100 + duration 200 结束
        let out = a.apply(&n);
        assert_eq!(out.props["width"], "100.000");
    }

    #[test]
    fn animator_all_expands_present_props() {
        let mut a = Animator::new();
        let mut n = node(&[
            ("transition", "all 200ms linear"),
            ("opacity", "0"),
            ("width", "0"),
            ("bg", "#000000"),
            ("transition-all-ignore", "keep"),
        ]);
        n.id = "allnode".into();
        a.set_now(0);
        a.apply(&n);
        n.props.insert("opacity".into(), "1".into());
        n.props.insert("width".into(), "50".into());
        n.props.insert("bg".into(), "#ffffff".into());
        n.props
            .insert("transition-all-ignore".into(), "changed".into());
        a.set_now(1000); // 启动动画
        a.apply(&n);
        a.set_now(1100); // 中点
        let out = a.apply(&n);
        let op: f32 = out.props["opacity"].parse().unwrap();
        let w: f32 = out.props["width"].parse().unwrap();
        assert!((op - 0.5).abs() < 0.02, "opacity 中点≈0.5");
        assert!((w - 25.0).abs() < 1.0, "width 中点≈25");
        assert_eq!(out.props["bg"], "#808080ff", "bg 中点灰");
        assert_eq!(
            out.props["transition-all-ignore"], "changed",
            "非白名单属性不被 all 动画改写"
        );
    }

    #[test]
    fn animator_color_retarget_smooth() {
        // 中途改向：从当前插值色起新动画，不跳变。
        let mut a = Animator::new();
        let mut n = node(&[("transition", "bg 200ms linear"), ("bg", "#000000")]);
        n.id = "rt".into();
        a.set_now(0);
        a.apply(&n);
        n.props.insert("bg".into(), "#ffffff".into());
        a.set_now(1000);
        a.apply(&n);
        a.set_now(1100); // 50% → 中灰
        let mid = a.apply(&n);
        let mid_color = mid.props["bg"].clone();
        // mid_color≈#808080，解析出当前通道作为改向起点。
        let (mr, _, _, _) = parse_color_rgba(&mid_color).unwrap();
        assert!((mr as i32 - 128).abs() <= 1, "中点应≈128，got {}", mr);
        // 改向到纯红：改向瞬间应从「当前色」平滑接续，不跳变。
        n.props.insert("bg".into(), "#ff0000".into());
        a.set_now(1101);
        let out = a.apply(&n);
        let (rr, _, _, _) = parse_color_rgba(&out.props["bg"]).unwrap();
        assert!((rr as i32 - mr as i32).abs() <= 1, "改向瞬间仍在当前色");
        a.set_now(1301); // 1101 + 200
        let out = a.apply(&n);
        assert_eq!(out.props["bg"], "#ff0000ff", "200ms 后到红色");
    }

    // ---------- 内嵌关键帧动画 ----------

    fn kf_node(json: &str, dur: &str) -> SceneNode {
        node(&[("animation", dur), ("animation-keyframes", json)])
    }

    #[test]
    fn keyframes_parse_offset_forms() {
        assert_eq!(parse_offset("0.5"), Some(0.5));
        assert_eq!(parse_offset("50%"), Some(0.5));
        assert_eq!(parse_offset("100%"), Some(1.0));
        assert_eq!(parse_offset("abc"), None);
    }

    #[test]
    fn keyframes_parse_json() {
        let json = r##"[{"offset":"0","props":{"opacity":"0","bg":"#000000"}},{"offset":"1","props":{"opacity":"1","bg":"#ffffff"}}]"##;
        let kfs = parse_keyframes(json);
        assert_eq!(kfs.len(), 2);
        assert_eq!(kfs[0].offset, 0.0);
        assert_eq!(kfs[0].props["opacity"], "0");
        assert_eq!(kfs[1].offset, 1.0);
        assert_eq!(kfs[1].props["bg"], "#ffffff");
    }

    #[test]
    fn keyframes_parse_invalid_falls_back() {
        assert!(parse_keyframes("not json").is_empty());
        assert!(parse_keyframes("{}").is_empty()); // 非数组
        // 缺 offset 的帧用 0.0 兜底，不 panic。
        let kfs = parse_keyframes(r#"[{"props":{"opacity":"1"}}]"#);
        assert_eq!(kfs.len(), 1);
        assert_eq!(kfs[0].offset, 0.0);
    }

    #[test]
    fn keyframes_sample_opacity_midpoint() {
        // 0ms→opacity 0，1000ms→opacity 1；500ms 应≈0.5。
        let json = r##"[{"offset":"0","props":{"opacity":"0"}},{"offset":"1","props":{"opacity":"1"}}]"##;
        let spec = parse_animation("blink 1000ms infinite").unwrap();
        let spec = AnimationSpec {
            keyframes: parse_keyframes(json),
            ..spec
        };
        let out = spec.sample_keyframes(500);
        let op: f32 = out.iter().find(|(k, _)| k == "opacity").unwrap().1.parse().unwrap();
        assert!((op - 0.5).abs() < 0.01, "中点 opacity≈0.5，got {}", op);
    }

    #[test]
    fn keyframes_sample_color_midpoint() {
        // #000000 → #ffffff；中点为中灰。
        let json = r##"[{"offset":"0","props":{"bg":"#000000"}},{"offset":"1","props":{"bg":"#ffffff"}}]"##;
        let spec = AnimationSpec {
            keyframes: parse_keyframes(json),
            ..parse_animation("blink 1000ms").unwrap()
        };
        let out = spec.sample_keyframes(500);
        let bg = &out.iter().find(|(k, _)| k == "bg").unwrap().1;
        let (r, _, _, _) = parse_color_rgba(bg).unwrap();
        assert!((r as i32 - 128).abs() <= 1, "中点应≈128，got {}", r);
    }

    #[test]
    fn keyframes_sample_transform_midpoint() {
        // translateX(0) → translateX(100px)；中点为 50px。
        let json = r##"[{"offset":"0","props":{"transform":"translate(0px, 0px) scale(1)"}},{"offset":"1","props":{"transform":"translate(100px, 0px) scale(1)"}}]"##;
        let spec = AnimationSpec {
            keyframes: parse_keyframes(json),
            ..parse_animation("blink 1000ms").unwrap()
        };
        let out = spec.sample_keyframes(500);
        let tr = &out.iter().find(|(k, _)| k == "transform").unwrap().1;
        let t = parse_transform(tr);
        assert!((t.translate_x - 50.0).abs() < 0.01, "中点 translateX≈50，got {}", t.translate_x);
    }

    #[test]
    fn keyframes_sample_three_frames_piecewise() {
        // 0→0.5→1，offset 0/0.5/1；t=0.25 落在首段中点 → opacity 0.25。
        let json = r##"[{"offset":"0","props":{"opacity":"0"}},{"offset":"0.5","props":{"opacity":"0.5"}},{"offset":"1","props":{"opacity":"1"}}]"##;
        let spec = AnimationSpec {
            keyframes: parse_keyframes(json),
            ..parse_animation("blink 1000ms").unwrap()
        };
        let out = spec.sample_keyframes(250);
        let op: f32 = out.iter().find(|(k, _)| k == "opacity").unwrap().1.parse().unwrap();
        assert!((op - 0.25).abs() < 0.01, "t=0.25 应≈0.25，got {}", op);
    }

    #[test]
    fn keyframes_sample_before_after_bounds() {
        // t 落在首帧前/末帧后，输出对应端点帧（不 panic）。
        let json = r##"[{"offset":"0.2","props":{"opacity":"0.2"}},{"offset":"0.8","props":{"opacity":"0.8"}}]"##;
        let spec = AnimationSpec {
            keyframes: parse_keyframes(json),
            ..parse_animation("blink 1000ms").unwrap()
        };
        let out0 = spec.sample_keyframes(0); // t=0 < 0.2 → 首帧
        let op0: f32 = out0.iter().find(|(k, _)| k == "opacity").unwrap().1.parse().unwrap();
        assert!((op0 - 0.2).abs() < 0.01);
        let out1 = spec.sample_keyframes(900); // t=0.9 > 0.8 → 末帧
        let op1: f32 = out1.iter().find(|(k, _)| k == "opacity").unwrap().1.parse().unwrap();
        assert!((op1 - 0.8).abs() < 0.01);
    }

    #[test]
    fn keyframes_finite_iterations_stop() {
        let json = r##"[{"offset":"0","props":{"opacity":"0"}},{"offset":"1","props":{"opacity":"1"}}]"##;
        let spec = AnimationSpec {
            keyframes: parse_keyframes(json),
            ..parse_animation("blink 1000ms 2").unwrap()
        };
        assert!(!spec.sample_keyframes(1999).is_empty(), "未结束应活跃");
        assert!(spec.sample_keyframes(2000).is_empty(), "结束后不覆盖");
    }

    #[test]
    fn keyframes_animator_writes_to_tree() {
        // 端到端：Animator.apply 把关键帧采样值写进临时树，常驻树不污染。
        let json = r##"[{"offset":"0","props":{"opacity":"0"}},{"offset":"1","props":{"opacity":"1"}}]"##;
        let n = kf_node(json, "keyframes 1000ms infinite");
        let mut a = Animator::new();
        a.set_now(500);
        let out = a.apply(&n);
        let op: f32 = out.props["opacity"].parse().unwrap();
        assert!((op - 0.5).abs() < 0.01, "临时树 opacity≈0.5，got {}", op);
        assert!(!n.props.contains_key("opacity"), "常驻树不被污染");
        assert!(a.has_active_animation(), "关键帧动画应维持重绘");
    }

    #[test]
    fn keyframes_animation_from_props_without_shorthand() {
        // 只有 animation-keyframes、无 animation 简写串时，也能构造 spec（默认 1s）。
        let n = node(&[("animation-keyframes", r##"[{"offset":"0","props":{"opacity":"0"}}]"##)]);
        let spec = animation_from_props(&n).expect("应识别关键帧动画");
        assert_eq!(spec.duration_ms, 1000);
        assert_eq!(spec.keyframes.len(), 1);
    }

    // ===== 跨层契约：fixture 为 gox-core Style.Props() 真实产出 =====
    // gox-core 的 AnimationStyle（自定义关键帧、无内置 name）展平后：
    //   animation           = "2000ms 3"
    //   animation-keyframes = [{"offset":"0","props":{...}},{"offset":"0.5",...},{"offset":"1",...}]
    // 简写串无 "blink" 前缀，Rust 必须仍能解析出 duration/iterations，
    // 否则自定义动画的时长与次数会静默丢失，被默认 1000ms/infinite 覆盖。

    #[test]
    fn contract_custom_animation_no_name_parses_duration_and_iterations() {
        let n = node(&[
            ("animation", "2000ms 3"),
            (
                "animation-keyframes",
                r##"[{"offset":"0","props":{"opacity":"0"}},{"offset":"1","props":{"opacity":"1"}}]"##,
            ),
        ]);
        let spec = animation_from_props(&n).expect("自定义关键帧动画应被识别");
        assert_eq!(spec.duration_ms, 2000, "无 name 简写串的 duration 必须解析");
        assert_eq!(spec.iterations, 3, "无 name 简写串的 iterations 必须解析");
        assert_eq!(spec.keyframes.len(), 2);
    }

    #[test]
    fn contract_custom_animation_seconds_unit_and_infinite() {
        let n = node(&[
            ("animation", "1.5s infinite"),
            (
                "animation-keyframes",
                r##"[{"offset":"0","props":{"opacity":"0"}},{"offset":"1","props":{"opacity":"1"}}]"##,
            ),
        ]);
        let spec = animation_from_props(&n).expect("自定义关键帧动画应被识别");
        assert_eq!(spec.duration_ms, 1500, "秒单位时长须解析");
        assert_eq!(spec.iterations, -1, "infinite 须解析为 -1");
    }

    #[test]
    fn contract_real_goxcore_json_parses_all_props() {
        // gox-core 真实编码：props 键是 kebab/短名（bg/opacity/transform）。
        let n = node(&[
            ("animation", "1000ms -1"),
            (
                "animation-keyframes",
                r##"[{"offset":"0","props":{"bg":"#000000","opacity":"0","transform":"translateX(-100px)"}},{"offset":"0.5","props":{"opacity":"0.5"}},{"offset":"1","props":{"bg":"#ffffff","opacity":"1","transform":"translateX(0px)"}}]"##,
            ),
        ]);
        let spec = animation_from_props(&n).expect("应识别");
        assert_eq!(spec.keyframes.len(), 3);
        assert_eq!(spec.keyframes[0].props.get("opacity").unwrap(), "0");
        assert_eq!(spec.keyframes[0].props.get("bg").unwrap(), "#000000");
        assert_eq!(
            spec.keyframes[0].props.get("transform").unwrap(),
            "translateX(-100px)"
        );
        // 中点插值：opacity 0→1 在 t=0.5 应≈0.5。
        let out = spec.sample_keyframes(500);
        let op: f32 = out
            .iter()
            .find(|(k, _)| k == "opacity")
            .map(|(_, v)| v.parse().unwrap())
            .expect("应输出 opacity");
        assert!((op - 0.5).abs() < 0.01, "t=0.5 opacity≈0.5, got {}", op);
    }

    #[test]
    fn contract_out_of_order_offsets_sorted() {
        // gox-core 不排序，开发者可能乱序书写；后端必须按 offset 排序后再采样。
        let n = node(&[
            ("animation", "1000ms -1"),
            (
                "animation-keyframes",
                r##"[{"offset":"1","props":{"opacity":"1"}},{"offset":"0","props":{"opacity":"0"}},{"offset":"0.5","props":{"opacity":"0.5"}}]"##,
            ),
        ]);
        let spec = animation_from_props(&n).expect("应识别");
        assert_eq!(spec.keyframes[0].offset, 0.0, "首帧应是 offset=0");
        assert_eq!(spec.keyframes[2].offset, 1.0, "末帧应是 offset=1");
        let out = spec.sample_keyframes(500);
        let op: f32 = out
            .iter()
            .find(|(k, _)| k == "opacity")
            .map(|(_, v)| v.parse().unwrap())
            .expect("应输出 opacity");
        assert!((op - 0.5).abs() < 0.01, "乱序输入中点 opacity≈0.5, got {}", op);
    }

    #[test]
    fn contract_duplicate_offsets_no_panic() {
        // 重复 offset（span=0）不得 panic，也不得除零产生 NaN。
        let n = node(&[
            ("animation", "1000ms -1"),
            (
                "animation-keyframes",
                r##"[{"offset":"0.5","props":{"opacity":"0"}},{"offset":"0.5","props":{"opacity":"1"}}]"##,
            ),
        ]);
        let spec = animation_from_props(&n).expect("应识别");
        let out = spec.sample_keyframes(500);
        for (_, v) in out {
            assert!(!v.contains("NaN"), "不得产出 NaN: {}", v);
        }
    }

    #[test]
    fn contract_numeric_offset_and_prop_values() {
        // gox-core 的 offset 编码为字符串，但后端也应容忍数字（历史/手写路径）。
        let n = node(&[
            ("animation", "1000ms -1"),
            (
                "animation-keyframes",
                r##"[{"offset":0,"props":{"opacity":0}},{"offset":1,"props":{"opacity":1}}]"##,
            ),
        ]);
        let spec = animation_from_props(&n).expect("应识别");
        assert_eq!(spec.keyframes.len(), 2);
        let out = spec.sample_keyframes(500);
        let op: f32 = out
            .iter()
            .find(|(k, _)| k == "opacity")
            .map(|(_, v)| v.parse().unwrap())
            .expect("应输出 opacity");
        assert!((op - 0.5).abs() < 0.01, "数字 offset/prop 中点≈0.5, got {}", op);
    }

    // ===== 内容寻址缓存正确性 =====

    #[test]
    fn cache_keyframes_same_string_equivalent() {
        // 同一 JSON 串连续解析（第二次走缓存 clone）结果必须完全等价。
        let json = r##"[{"offset":"0","props":{"opacity":"0","bg":"#000"}},{"offset":"1","props":{"opacity":"1","bg":"#fff"}}]"##;
        let first = parse_keyframes(json);
        let second = parse_keyframes(json);
        assert_eq!(first.len(), second.len());
        for (a, b) in first.iter().zip(second.iter()) {
            assert_eq!(a.offset, b.offset);
            assert_eq!(a.props, b.props);
        }
        // 缓存值是 clone，不是共享引用：改一份不影响另一份。
        let mut mutated = second.clone();
        mutated[0].props.insert("opacity".into(), "9".into());
        assert_eq!(parse_keyframes(json)[0].props["opacity"], "0");
    }

    #[test]
    fn cache_keyframes_different_strings_distinct() {
        let a = r##"[{"offset":"0","props":{"opacity":"0"}}]"##;
        let b = r##"[{"offset":"0","props":{"opacity":"1"}}]"##;
        assert_eq!(parse_keyframes(a)[0].props["opacity"], "0");
        assert_eq!(parse_keyframes(b)[0].props["opacity"], "1");
        // 再次交叉确认缓存未串味。
        assert_eq!(parse_keyframes(a)[0].props["opacity"], "0");
    }

    #[test]
    fn cache_keyframes_preserves_sort_and_bad_fallback() {
        // 乱序串：首次解析已排序；缓存命中后仍须是排序结果。
        let unordered = r##"[{"offset":"1","props":{"opacity":"1"}},{"offset":"0","props":{"opacity":"0"}}]"##;
        let first = parse_keyframes(unordered);
        let cached = parse_keyframes(unordered);
        assert_eq!(first[0].offset, 0.0);
        assert_eq!(cached[0].offset, 0.0);
        // 坏 JSON 缓存为空表，不 panic、不污染后续合法串。
        assert!(parse_keyframes("not json").is_empty());
        assert!(parse_keyframes("not json").is_empty());
        assert!(!parse_keyframes(unordered).is_empty());
    }

    #[test]
    fn cache_pseudo_json_equivalent_and_fallback() {
        let json = r##"{"bg":"#eee","color":"#333"}"##;
        let first = parse_pseudo_json(json).unwrap();
        let second = parse_pseudo_json(json).unwrap();
        assert_eq!(first, second);
        // 非法 JSON 缓存为 None，不影响合法串。
        assert!(parse_pseudo_json("not json").is_none());
        assert!(parse_pseudo_json("not json").is_none());
        assert_eq!(parse_pseudo_json(json).unwrap().len(), 2);
    }

    #[test]
    fn cache_pseudo_overlay_semantics_unchanged() {
        // 缓存路径下 hover 覆盖语义不变：命中写值、未命中不动。
        let mut props = HashMap::new();
        props.insert("bg".to_string(), "#fff".to_string());
        props.insert("&:hover".to_string(), r##"{"bg":"#eee","color":"#333"}"##.to_string());
        assert!(overlay_pseudo(&mut props, "&:hover"));
        assert_eq!(props["bg"], "#eee");
        assert_eq!(props["color"], "#333");
        // 第二次调用（走缓存）仍幂等。
        assert!(overlay_pseudo(&mut props, "&:hover"));
        assert_eq!(props["bg"], "#eee");
        // 无子表的伪状态返回 false。
        assert!(!overlay_pseudo(&mut props, "&:focus"));
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use crate::binprotocol::NodeType;

    #[test]
    fn parse_edges_shorthand() {
        assert_eq!(parse_edges("10"), Some([10.0, 10.0, 10.0, 10.0]));
        assert_eq!(parse_edges("10 20"), Some([10.0, 20.0, 10.0, 20.0]));
        assert_eq!(parse_edges("1 2 3"), Some([1.0, 2.0, 3.0, 2.0]));
        assert_eq!(parse_edges("1 2 3 4"), Some([1.0, 2.0, 3.0, 4.0]));
        assert_eq!(parse_edges("10px 20px"), Some([10.0, 20.0, 10.0, 20.0]));
        assert_eq!(parse_edges("junk"), None);
        assert_eq!(parse_edges("1 2 x"), None);
    }

    #[test]
    fn whitespace_collapse_semantics() {
        assert_eq!(collapse_whitespace("  a \t b\nc  "), "a b c");
        assert!(white_space_collapses("normal"));
        assert!(white_space_collapses("NOWRAP"));
        assert!(white_space_collapses("pre-line"));
        assert!(!white_space_collapses(""));
        assert!(!white_space_collapses("pre"));
        assert!(!white_space_collapses("pre-wrap"));
        // pre-line：行内折叠、保留 \n 硬换行
        assert_eq!(
            collapse_whitespace_keep_newlines("  a \t b\n  c   d  "),
            "a b\nc d"
        );
        assert!(white_space_nowrap("nowrap"));
        assert!(white_space_nowrap("PRE"));
        assert!(!white_space_nowrap("normal"));
        assert!(!white_space_nowrap("pre-wrap"));
    }

    #[test]
    fn font_weight_parsing() {
        let mut p = std::collections::HashMap::new();
        // font-weight 优先于 weight
        p.insert("font-weight".into(), "500".into());
        p.insert("weight".into(), "bold".into());
        assert_eq!(font_weight_from_props(&p), Some(500));
        p.insert("font-weight".into(), "bold".into());
        assert_eq!(font_weight_from_props(&p), Some(700));
        p.remove("font-weight");
        assert_eq!(font_weight_from_props(&p), Some(700), "weight 兜底");
        p.insert("weight".into(), "900".into());
        assert_eq!(font_weight_from_props(&p), Some(900));
        p.insert("weight".into(), "50".into());
        assert_eq!(font_weight_from_props(&p), Some(100), "clamp 到 100");
        p.insert("weight".into(), "normal".into());
        assert_eq!(font_weight_from_props(&p), Some(400));
    }

    #[test]
    fn text_align_line_height_helpers() {
        assert_eq!(text_align_of("center"), 1);
        assert_eq!(text_align_of("Right"), 2);
        assert_eq!(text_align_of("end"), 2);
        assert_eq!(text_align_of("start"), 0);
        assert_eq!(text_align_of("junk"), 0);
        assert_eq!(line_height_of("1.5"), (1.5, 0.0));
        assert_eq!(line_height_of("24px"), (0.0, 24.0));
        assert_eq!(line_height_of("30"), (0.0, 30.0), "无 px 的 30 视作绝对值");
        assert_eq!(line_height_of("junk"), (0.0, 0.0));
        assert!((align_offset(1, 100.0, 40.0) - 30.0).abs() < 0.01);
        assert!((align_offset(2, 100.0, 40.0) - 60.0).abs() < 0.01);
        assert_eq!(align_offset(0, 100.0, 40.0), 0.0);
        assert_eq!(align_offset(1, 40.0, 40.0), 0.0, "内容填满盒时无偏移");
    }

    #[test]
    fn z_index_parsed_into_style() {
        let mut props = std::collections::HashMap::new();
        props.insert("z-index".to_string(), "-5".to_string());
        let n = crate::scene::SceneNode {
            typ: NodeType::Div,
            kind: "div".into(),
            id: "n".into(),
            text: String::new(),
            nid: 1011,
            props,
            events: vec![],
            children: vec![],
        };
        assert_eq!(parse_style(&n).z_index, -5);
    }

    // ---- 描边 alpha 保留回归：Modal 发丝高光 #ffffff14 不得被画成纯白实线 ----

    #[test]
    fn parse_color_rgba_keeps_alpha_for_hairline_tokens() {
        // AppleTheme 真实 token：8% 白高光描边、60% 黑遮罩、95% 不透明面板。
        assert_eq!(parse_color_rgba("#ffffff14"), Some((255, 255, 255, 0x14)));
        assert_eq!(parse_color_rgba("#00000099"), Some((0, 0, 0, 0x99)));
        assert_eq!(parse_color_rgba("#1e1e1ef2"), Some((0x1e, 0x1e, 0x1e, 0xf2)));
        // 大小写不敏感；不带 alpha 的 6 位 hex 补 255。
        assert_eq!(parse_color_rgba("#FFFFFF14"), Some((255, 255, 255, 0x14)));
        assert_eq!(parse_color_rgba("#ffffff"), Some((255, 255, 255, 255)));
        // 3 位缩写扩位后 alpha=255。
        assert_eq!(parse_color_rgba("#fff"), Some((255, 255, 255, 255)));
        // 旧 parse_color 会丢掉 alpha——固化差异，防止有人用它解析 border。
        assert_eq!(crate::util::parse_color("#ffffff14"), (255, 255, 255));
    }

    #[test]
    fn parse_box_shadow_keeps_alpha() {
        // ShadowModal = "0 20px 56px 0 #00000066" 的 alpha 必须保留。
        let sh = parse_box_shadow("0 20px 56px 0 #00000066").unwrap();
        assert_eq!((sh.offset_y, sh.blur, sh.spread), (20.0, 56.0, 0.0));
        assert_eq!(sh.color, (0, 0, 0, 0x66));
    }
}

#[cfg(test)]
mod bench_tests {
    use super::*;
    use std::time::Instant;

    /// 缓存 vs 无缓存的真实成本对照。release 基准：`cargo test --release --lib bench_tests -- --ignored --nocapture`
    /// 常规测试默认忽略（含 20 万次循环，避免拖慢 CI）。
    #[test]
    #[ignore = "release benchmark"]
    fn bench_keyframes_cache_vs_parse() {
        const KF: &str = r##"[{"offset":"0","props":{"bg":"#000000","opacity":"0","transform":"translateX(-100px)"}},{"offset":"0.5","props":{"opacity":"0.5"}},{"offset":"1","props":{"bg":"#ffffff","opacity":"1","transform":"translateX(0px)"}}]"##;
        let n = 200_000;

        // 预热缓存，确保命中路径。
        let _ = parse_keyframes(KF);
        let t = Instant::now();
        let mut sink = 0usize;
        for _ in 0..n {
            sink += parse_keyframes(KF).len();
        }
        let cached = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        let t = Instant::now();
        for _ in 0..n {
            sink += parse_keyframes_uncached(KF).len();
        }
        let uncached = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        println!(
            "BENCH parse_keyframes: cached {:.3} us/call, uncached {:.3} us/call, {:.1}x (sink={})",
            cached, uncached, uncached / cached, sink
        );
        assert!(sink > 0);
    }

    #[test]
    #[ignore = "release benchmark"]
    fn bench_pseudo_cache_vs_parse() {
        const PSEUDO: &str = r##"{"bg":"#eeeeee","color":"#333333","border-color":"#cccccc","opacity":"0.9"}"##;
        let n = 200_000;
        let _ = parse_pseudo_json(PSEUDO);
        let t = Instant::now();
        let mut sink = 0usize;
        for _ in 0..n {
            sink += parse_pseudo_json(PSEUDO).map(|v| v.len()).unwrap_or(0);
        }
        let cached = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        let t = Instant::now();
        for _ in 0..n {
            sink += parse_pseudo_json_uncached(PSEUDO).map(|v| v.len()).unwrap_or(0);
        }
        let uncached = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        println!(
            "BENCH parse_pseudo_json: cached {:.3} us/call, uncached {:.3} us/call, {:.1}x (sink={})",
            cached, uncached, uncached / cached, sink
        );
        assert!(sink > 0);
    }

    /// 高刷每帧 style 管线：典型 200 节点树上，动画帧必经的三段成本——
    /// tree_has_animation（全树扫描，每帧被 prepare/needs_continuous_redraw 各调一次）、
    /// Animator::apply（整树深拷贝 + 逐节点解析 transition/animation）、
    /// apply_pseudo_state_inplace（在 apply 的临时树上原地覆盖，零克隆）。
    /// release: cargo test --release --lib bench_tests -- --ignored --nocapture
    #[test]
    #[ignore = "release benchmark"]
    fn bench_per_frame_style_pipeline() {
        const KF: &str = r##"[{"offset":"0","props":{"bg":"#000000","opacity":"0"}},{"offset":"0.5","props":{"opacity":"0.5"}},{"offset":"1","props":{"bg":"#ffffff","opacity":"1"}}]"##;

        fn mk(id: &str, props: &[(&str, &str)]) -> SceneNode {
            let mut p = HashMap::new();
            for (k, v) in props {
                p.insert(k.to_string(), v.to_string());
            }
            SceneNode {
                typ: crate::binprotocol::NodeType::Div,
                kind: "div".into(),
                id: id.into(),
                nid: 0,
                text: String::new(),
                props: p,
                events: vec![],
                children: vec![],
            }
        }

        let mut tree = mk("root", &[("bg", "#ffffff")]);
        for i in 0..200 {
            let mut n = mk(
                &format!("n{i}"),
                &[
                    ("bg", "#f0f0f0"),
                    ("color", "#333333"),
                    ("padding", "4px"),
                    ("border-radius", "8px"),
                    ("opacity", "1"),
                ],
            );
            if i == 0 {
                n.props
                    .insert("animation".into(), "blink 1000ms infinite".into());
                n.props.insert(
                    "&:hover".into(),
                    r##"{"bg":"#eeeeee","color":"#333333"}"##.into(),
                );
            }
            if i == 1 {
                n.props
                    .insert("transition".into(), "opacity 300ms ease".into());
            }
            if i == 2 {
                n.props.insert("animation".into(), "2000ms -1".into());
                n.props.insert("animation-keyframes".into(), KF.into());
            }
            tree.children.push(n);
        }

        let n = 20_000;
        let mut sink = 0usize;

        let t = Instant::now();
        for _ in 0..n {
            sink += tree_has_animation(&tree) as usize;
        }
        let scan = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        let mut animator = Animator::new();
        animator.set_now(16);
        let t = Instant::now();
        for i in 0..n {
            animator.set_now((i % 2000) as u128);
            let a = animator.apply(&tree);
            sink += a.children.len();
        }
        let apply = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        let t = Instant::now();
        for _ in 0..n {
            let mut s = tree.clone();
            apply_pseudo_state_inplace(&mut s, Some("n0"), None, None);
            sink += s.children.len();
        }
        let pseudo = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        println!(
            "BENCH per-frame style pipeline (200 nodes): scan {:.2} us, apply {:.2} us, pseudo(inplace) {:.2} us, total {:.2} us (sink={})",
            scan,
            apply,
            pseudo,
            scan + apply + pseudo,
            sink
        );
        assert!(sink > 0);
    }

    /// render 真实路径：Animator::apply 产出的临时树上直接原地覆盖伪状态，
    /// 只有一次整树 clone。对照旧路径（apply + apply_pseudo_state 二次 clone），
    /// 量化"消除第二次深拷贝"的真实每帧收益。
    #[test]
    #[ignore = "release benchmark"]
    fn bench_render_style_path_real_vs_old() {
        const KF: &str = r##"[{"offset":"0","props":{"opacity":"0"}},{"offset":"1","props":{"opacity":"1"}}]"##;

        fn mk(id: &str, props: &[(&str, &str)]) -> SceneNode {
            let mut p = HashMap::new();
            for (k, v) in props {
                p.insert(k.to_string(), v.to_string());
            }
            SceneNode {
                typ: crate::binprotocol::NodeType::Div,
                kind: "div".into(),
                id: id.into(),
                nid: 0,
                text: String::new(),
                props: p,
                events: vec![],
                children: vec![],
            }
        }

        let mut tree = mk("root", &[("bg", "#ffffff")]);
        for i in 0..200 {
            let mut n = mk(
                &format!("n{i}"),
                &[
                    ("bg", "#f0f0f0"),
                    ("color", "#333333"),
                    ("opacity", "1"),
                ],
            );
            if i == 0 {
                n.props
                    .insert("animation".into(), "blink 1000ms infinite".into());
                n.props.insert(
                    "&:hover".into(),
                    r##"{"bg":"#eeeeee"}"##.into(),
                );
            }
            if i == 1 {
                n.props
                    .insert("transition".into(), "opacity 300ms ease".into());
            }
            if i == 2 {
                n.props.insert("animation".into(), "2000ms -1".into());
                n.props.insert("animation-keyframes".into(), KF.into());
            }
            tree.children.push(n);
        }

        let n = 20_000;
        let mut sink = 0usize;

        // 真实路径：apply + 原地覆盖（一次 clone）
        let mut a_real = Animator::new();
        let t = Instant::now();
        for i in 0..n {
            a_real.set_now((i % 2000) as u128);
            let mut styled = a_real.apply(&tree);
            apply_pseudo_state_inplace(&mut styled, Some("n0"), None, None);
            sink += styled.children.len();
        }
        let real = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        // 旧路径：apply + apply_pseudo_state（两次 clone）
        let mut a_old = Animator::new();
        let t = Instant::now();
        for i in 0..n {
            a_old.set_now((i % 2000) as u128);
            let animated = a_old.apply(&tree);
            let styled = apply_pseudo_state(&animated, Some("n0"), None, None);
            sink += styled.children.len();
        }
        let old = t.elapsed().as_secs_f64() * 1e6 / n as f64;

        println!(
            "BENCH render style path (200 nodes): old(2 clones) {:.2} us, real(1 clone+inplace) {:.2} us, saved {:.2} us ({:.1}x) (sink={})",
            old,
            real,
            old - real,
            old / real,
            sink
        );
        assert!(sink > 0);
    }
}
