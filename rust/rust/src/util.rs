//! 渲染内核共享工具：文本测量（Taffy 回调）与属性解析（颜色/尺寸/字体）。
//! 从 render.rs 拆出（阶段 3 第二步），paint.rs 与 render.rs 共用。

// 文本测量上下文：继承后的字号 + 行高（像素，0=默认 1.35×size）+ 文本内容
// + 是否 nowrap。Taffy 在布局期回调测宽。行高/折行/折叠语义必须与 emit/绘制端
// 同口径，否则布局高度与文字落点错位。
#[derive(Clone)]
pub(crate) struct TextMeasure {
    pub(crate) text: String,
    pub(crate) size: f32,
    pub(crate) line_height: f32,
    /// white-space:nowrap → 不自动折行（仍按显式 \n）。
    pub(crate) nowrap: bool,
    /// letter-spacing 字间距（像素）。measure 口径：宽度 = Σ字符 advance + (字符数-1)×spacing。
    pub(crate) letter_spacing: f32,
    /// 超长英文单词行宽不足时是否逐字硬断（word-break/overflow-wrap，CSS 继承）。
    pub(crate) long_word_break: crate::wrap::LongWordBreak,
    /// line-clamp 行数（0=不限）。measure 端据此限制行数，布局高度随之截断。
    pub(crate) line_clamp: usize,
    /// measure 阶段算出的折行结果，供绘制端复用（根治 Issue 2：绘制端若用文本
    /// 自身盒宽重新折行，会与 measure 的 avail.width 口径不一致——差 0.88px
    /// 即可把 1 行折成 2 行、第二行溢出被裁剪、整段文字消失）。由 measure_text
    /// 在 compute_layout 期间写入；绘制端经 taffy.get_node_context 读回。
    pub(crate) wrapped: Vec<String>,
}

pub(crate) fn measure_text(
    known: taffy::geometry::Size<Option<f32>>,
    avail: taffy::geometry::Size<taffy::style::AvailableSpace>,
    ctx: Option<&mut TextMeasure>,
) -> taffy::geometry::Size<f32> {
    if let taffy::geometry::Size {
        width: Some(w),
        height: Some(h),
    } = known
    {
        return taffy::geometry::Size {
            width: w,
            height: h,
        };
    }
    let Some(c) = ctx else {
        return taffy::geometry::Size::ZERO;
    };
    // 可用宽度：Definite(w) 时用 w 作为折行上限；MinContent/MaxContent 不折。
    // 与绘制端共用 wrap_text 口径，保证行数一致。
    let max_width = match avail.width {
        taffy::style::AvailableSpace::Definite(w) if w > 0.0 => w,
        _ => 0.0,
    };
    let mut lines = crate::wrap::wrap_text(
        &c.text,
        c.size,
        max_width,
        c.nowrap,
        c.long_word_break,
    );
    clamp_lines_with_ellipsis(&mut lines, c.line_clamp, c.size, max_width, c.letter_spacing);
    // 每行宽度 = Σ字符 advance + (该行字符数-1)×letter-spacing（CSS/cosmic 同口径，
    // 最后一字后不加）。取最长行作为测量宽度，行数由 wrap_text 统一决定。
    let line_w = lines
        .iter()
        .map(|l| {
            let mut lw = crate::wrap::text_width(l, c.size);
            let n = l.chars().count() as f32;
            if n > 1.0 {
                lw += (n - 1.0) * c.letter_spacing;
            }
            lw
        })
        .fold(0.0f32, f32::max);
    let line_h = if c.line_height > 0.0 {
        c.line_height
    } else {
        c.size * 1.35
    };
    // 把本次（Definite 可用宽下）的折行结果缓存进 context，供绘制端复用。
    // Taffy 在最终定尺寸时会用收缩后的可用宽再测一次，最后一次即为最终盒宽
    // 对应的折行——这样绘制端无需再拿自身盒宽重折，从根上消除两端口径差。
    c.wrapped = lines;
    taffy::geometry::Size {
        width: line_w,
        height: line_h * c.wrapped.len() as f32,
    }
}

pub(crate) fn canvas_ops_key(ops: &[crate::canvas::CanvasOp]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    for op in ops {
        op.op.hash(&mut h);
        for v in [
            op.x,
            op.y,
            op.w,
            op.h,
            op.cx,
            op.cy,
            op.r,
            op.x1,
            op.y1,
            op.x2,
            op.y2,
            op.radius,
            op.stroke_width,
        ] {
            v.to_bits().hash(&mut h);
        }
        for st in [&op.d, &op.fill, &op.stroke] {
            st.hash(&mut h);
        }
    }
    h.finish()
}

/// v2 位图命令流的逻辑 key：按 canvas 节点 ID 稳定，保证同一节点复用同一 tex id。
pub(crate) fn canvas_bitmap_logical_key(node_id: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    node_id.hash(&mut h);
    h.finish()
}

/// v2 位图像素的内容 key：按像素数据 hash，像素变化才重新上传（增量绘制的正确性保障）。
pub(crate) fn bitmap_pixels_key(data: &[u8]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    data.len().hash(&mut h);
    // 全量 hash 在 canvas 尺寸不大时可接受；超大位图可降采样，此处先保证正确性。
    data.hash(&mut h);
    h.finish()
}

pub(crate) fn parse_color(s: &str) -> (u8, u8, u8) {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix('#') {
        let h = if hex.len() == 3 {
            hex.chars()
                .map(|c| format!("{}{}", c, c))
                .collect::<String>()
        } else {
            hex.to_string()
        };
        if h.len() >= 6 {
            return (
                u8::from_str_radix(&h[0..2], 16).unwrap_or(255),
                u8::from_str_radix(&h[2..4], 16).unwrap_or(255),
                u8::from_str_radix(&h[4..6], 16).unwrap_or(255),
            );
        }
    }
    match s.to_lowercase().as_str() {
        "white" => (255, 255, 255),
        "black" => (0, 0, 0),
        _ => (226, 232, 240),
    }
}

pub(crate) fn parse_px(s: &str) -> Option<f32> {
    s.trim().trim_end_matches("px").trim().parse::<f32>().ok()
}

/// 加载平台补充字体（fontdb 自动扫描之外的兜底：精简 CI / Android/部分 ROM）。
///
/// 绘制端（render.rs）与测量端（util.rs）都必须调用本函数，保证两端 FontSystem
/// 的字体集合一致——否则测量用等宽字体、绘制回退比例字体，点击定位会偏移。
/// Windows/macOS 等平台 fontdb 已自动扫描系统字体（Consolas/Menlo/PingFang），
/// 不需要也不能用 Linux 路径去补——这里的路径仅在对应文件真实存在时才会命中。
pub(crate) fn load_extra_fonts(fs: &mut FontSystem) {
    #[cfg(target_os = "android")]
    let font_paths: &[&str] = &[
        "/system/fonts/DroidSansMono.ttf",
        "/system/fonts/DejaVuSansMono.ttf",
        "/system/fonts/NotoSansMono-Regular.ttf",
        "/system/fonts/RobotoMono-Regular.ttf",
        "/system/fonts/NotoSansCJK-Regular.ttc",
        "/system/fonts/NotoSansCJK-VF.ttf",
        "/system/fonts/NotoSansSC-Regular.ttf",
        "/system/fonts/NotoSansCJKsc-Regular.otf",
        "/system/fonts/Roboto-Regular.ttf",
    ];
    // 桌面：仅当这些 Linux 路径真实存在时才补加载（精简 CI 常见）；
    // Windows/macOS 上这些路径不存在，fontdb 已自动扫描系统字体，无需补。
    #[cfg(not(target_os = "android"))]
    let font_paths: &[&str] = &[
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
    ];
    for path in font_paths {
        // 静默跳过不存在的路径：桌面端 fontdb 已覆盖，这里只是精简环境兜底。
        let _ = fs.db_mut().load_font_file(path);
    }
}

/// 进程级只读字体族名集合，供族名存在性查询（resolve_family_stack）使用。
/// 与绘制/测量端同源：同样 FontSystem::new() + load_extra_fonts，
/// 保证"查询到的族名"在绘制端字体库里真实可用。
static FONT_FAMILIES: OnceLock<Vec<String>> = OnceLock::new();

fn font_families() -> &'static Vec<String> {
    FONT_FAMILIES.get_or_init(|| {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        let mut names: Vec<String> = fs
            .db()
            .faces()
            .flat_map(|face| face.families.iter().map(|(fam, _)| fam.clone()))
            .collect();
        names.sort();
        names.dedup();
        names
    })
}

/// 报告某个 CSS 族名是否在本机字体库中真实存在。
///
/// 精确匹配（区分大小写），与绘制端 shaping 口径一致：cosmic-text 用
/// `Family::Name(name)`，fontdb 内部按 `family.0 == name` 精确查找。若这里
/// 用大小写不敏感判定为存在、shaping 时却精确匹配失败，字体就会静默回退到
/// 默认族——所以查询口径必须与渲染口径一致，宁可漏判走兜底也不能误判。
pub(crate) fn family_exists(name: &str) -> bool {
    font_families().iter().any(|fam| fam == name)
}

/// 从 CSS font-family 栈解析出 cosmic-text 可用的族名。
/// 返回 None 表示沿用默认 SansSerif（含 system-ui/-apple-system/sans-serif 栈）。
/// 按 CSS 语义取栈里第一个本机存在的具体族名；都不存在且声明 monospace 意图时，
/// 回落到本机存在的等宽族（不再无条件替换成 DejaVu Sans Mono）。
pub(crate) fn parse_font_family(
    props: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let stack = props.get("font-family")?;
    resolve_family_stack(stack)
}

/// 从 CSS font-family 栈文本解析 cosmic-text 族名（parse_font_family 的无 props 核心）。
/// 供绘制端（props map）与测量端（C ABI 直传栈字符串）共用同一套解析语义。
/// 族名存在性查询走进程级字体库，与绘制/测量端字体集合一致。
pub(crate) fn resolve_family_stack(stack: &str) -> Option<String> {
    if stack.trim().is_empty() {
        return None;
    }
    resolve_family_stack_with(stack, family_exists)
}

/// 可注入字体存在性查询的族名解析核心（纯函数，便于表驱动测试各平台行为）。
///
/// `family_exists` 报告某个 CSS 族名在本机字体库中是否存在。CSS 语义：
/// 按字体栈优先级取第一个本机存在的具体族名；通用名（monospace / sans-serif
/// 等）不作为具体族名返回。若栈内具体族名都不存在且声明了 monospace 意图，
/// 则在本机候选等宽族里取第一个存在的，避免回落到比例字体。
pub(crate) fn resolve_family_stack_with<F>(stack: &str, family_exists: F) -> Option<String>
where
    F: Fn(&str) -> bool,
{
    // 等宽兜底候选：按跨平台优先级排列，取第一个本机存在的。
    // 与 Skia 端 monoFamilies 保持同一顺序与语义，避免两端解析结果漂移。
    const MONO_FALLBACKS: &[&str] = &[
        "Menlo",
        "SFMono-Regular",
        "Consolas",
        "DejaVu Sans Mono",
        "Noto Sans Mono",
        "Liberation Mono",
        "Courier New",
    ];

    let mut want_mono = false;
    let mut first_live_concrete: Option<String> = None;
    for raw in stack.split(',') {
        let name = raw.trim().trim_matches(|c| c == '"' || c == '\'');
        if name.is_empty() {
            continue;
        }
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            // 通用等宽名：只记意图，不作为具体族名返回。
            "monospace" | "ui-monospace" | "monospace ui" | "fixed" => {
                want_mono = true;
                continue;
            }
            // 其他通用名：跳过，保持系统默认语义。
            "sans-serif" | "serif" | "system-ui" | "system" | "-apple-system"
            | "ui-sans-serif" => continue,
            _ => {}
        }
        // 具体族名：取第一个本机存在的（CSS 字体栈语义），其余不再遍历。
        if family_exists(name) {
            first_live_concrete = Some(name.to_string());
            break;
        }
    }
    if first_live_concrete.is_some() {
        return first_live_concrete;
    }
    // 栈内具体族名都不存在：仅当声明了 monospace 意图时，回落本机存在的等宽族。
    if want_mono {
        for name in MONO_FALLBACKS {
            if family_exists(name) {
                return Some((*name).to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod family_resolution_tests {
    use super::*;

    /// 构造"本机已装字体集合"的查询闭包，族名大小写不敏感（CSS 语义）。
    fn installed<'a>(names: &'a [&'a str]) -> impl Fn(&str) -> bool + 'a {
        move |name: &str| names.iter().any(|n| n.eq_ignore_ascii_case(name))
    }

    /// 编辑器代码行字体栈（widgets.EditorCodeFont 的 Rust 侧等价串）。
    const EDITOR_STACK: &str = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace";

    #[test]
    fn mono_stack_resolves_to_first_installed_concrete_family() {
        // Windows：SFMono/Menlo 未装，Consolas 已装 → 必须命中 Consolas，
        // 而不是无条件替换成 Windows 默认没有的 DejaVu Sans Mono。
        let win = installed(&["Consolas", "Courier New", "Segoe UI", "Arial"]);
        assert_eq!(
            resolve_family_stack_with(EDITOR_STACK, &win).as_deref(),
            Some("Consolas"),
            "Windows 应命中栈里第一个本机存在的具体族名 Consolas"
        );

        // macOS：SFMono-Regular 排在 Menlo 前且已装 → 命中 SFMono-Regular。
        let mac = installed(&["SFMono-Regular", "Menlo", "Helvetica"]);
        assert_eq!(
            resolve_family_stack_with(EDITOR_STACK, &mac).as_deref(),
            Some("SFMono-Regular"),
            "macOS 应命中 SFMono-Regular"
        );

        // 老 macOS：只装了 Menlo → 命中 Menlo。
        let old_mac = installed(&["Menlo", "Helvetica"]);
        assert_eq!(
            resolve_family_stack_with(EDITOR_STACK, &old_mac).as_deref(),
            Some("Menlo"),
            "只有 Menlo 时应命中 Menlo"
        );
    }

    #[test]
    fn monospace_falls_back_to_installed_mono_not_fixed_dejavu() {
        // 栈里具体族名一个都没装，但本机装了 DejaVu Sans Mono → 回落等宽族。
        let linux = installed(&["Noto Sans", "DejaVu Sans Mono", "Liberation Mono"]);
        assert_eq!(
            resolve_family_stack_with(EDITOR_STACK, &linux).as_deref(),
            Some("DejaVu Sans Mono"),
            "栈内具体族名都不存在时，应回落本机存在的等宽族"
        );

        // 纯 monospace 通用名栈：也应取本机存在的等宽族，而非固定 DejaVu。
        let win = installed(&["Consolas"]);
        assert_eq!(
            resolve_family_stack_with("ui-monospace, monospace", &win).as_deref(),
            Some("Consolas"),
            "纯通用等宽栈在本机有 Consolas 时应取 Consolas"
        );
    }

    #[test]
    fn concrete_non_mono_family_is_preserved() {
        // 非等宽栈：第一个存在的具体族名原样返回（含引号去除）。
        let s = "\"Segoe UI\", Helvetica, sans-serif";
        let win = installed(&["Segoe UI", "Arial"]);
        assert_eq!(
            resolve_family_stack_with(s, &win).as_deref(),
            Some("Segoe UI"),
            "应返回第一个存在的具体族名并去掉引号"
        );

        // 都不存在 → None（绘制端用默认 SansSerif）。
        let none = installed(&[]);
        assert_eq!(
            resolve_family_stack_with(s, &none),
            None,
            "具体族名都不存在且无 monospace 意图时应返回 None"
        );
    }

    #[test]
    fn generic_names_are_skipped_not_returned_as_concrete() {
        let mac = installed(&["Helvetica"]);
        assert_eq!(
            resolve_family_stack_with("system-ui, -apple-system, sans-serif, serif", &mac),
            None,
            "纯通用名栈应返回 None（默认 SansSerif），不能把通用名当具体族名"
        );
    }
}

// ---- 编辑器字符 advance 实测（Go 桌面装配层注入 ui.SetCharWidth 用）----
//
// 语义与 skia 后端 MeasureEditorAdvances 对齐：narrow = ASCII 代表样本的平均
// advance；wide = CJK 代表字符的平均 advance（cosmic-text 自动 CJK 回退）。
// 点击换算（PickColumn）与光标渲染（PrefixWidth）依赖这两个值——不实测会让
// 点击定位随列号累计偏移。真实 shaping（glyphon Buffer）而非估算系数，与
// 绘制端 render.rs 的字形来源完全同源，保证测量值=渲染 advance。

use glyphon::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping};
use std::sync::{Mutex, OnceLock};

/// 窄字符代表样本：覆盖字母/数字/常见标点/空格（与 skia 端同一串）。
const ADVANCE_NARROW_SAMPLE: &str = "abcdefghij0123456789{}()<>=+-*/. ";
/// 宽字符代表样本：CJK（与 skia 端同一串）。
const ADVANCE_WIDE_SAMPLE: &str = "中中中中";

/// 进程级共享 FontSystem：字体库加载（扫描系统字体目录）开销大，测量是
/// 低频调用（装配层启动时一次），缓存后重复调用接近零开销（对齐 skia 语义）。
static MEASURE_FONT_SYSTEM: OnceLock<Mutex<FontSystem>> = OnceLock::new();

/// 未声明 font-family 时，绘制端与测量端共用的默认字体族。
///
/// 对齐 Web 端的现代 UI 字体设计：golden 基准页在 #root 上声明了
/// `-apple-system, system-ui, "Segoe UI", Roboto, "Noto Sans", sans-serif`
/// 这一「苹果风格现代 UI 栈」，未声明字体的文本据此解析。该栈在本机
/// （Linux Chromium，CDP 实测）落到 Noto Sans（无衬线）；Rust 默认族取
/// 同一族名以保证两端字形同源。Windows/macOS 上同一 CSS 栈会落到各自的
/// 系统 UI 字体（Segoe UI / San Francisco），那时走 `Family::SansSerif`
/// 由系统解析，保持与浏览器一致。
pub(crate) fn default_text_family() -> Family<'static> {
    #[cfg(target_os = "linux")]
    {
        Family::Name("Noto Sans")
    }
    #[cfg(not(target_os = "linux"))]
    {
        Family::SansSerif
    }
}

/// 真实 shaping 缓存：(size_bits, text) → 整行 advance。布局期 text_width 高频
/// 调用，命中缓存后零 shaping 开销；键含 size 位模式避免不同字号串味。
static TEXT_WIDTH_CACHE: OnceLock<Mutex<std::collections::HashMap<(u32, String), f32>>> =
    OnceLock::new();

/// 用真实字体 shaping 计算一段文本的 advance 宽度（像素）。
///
/// 仅用于绘制端 text-align 单行居中/右对齐定位（经 wrap::text_width_real），
/// 与绘制字形同源，让字形墨迹真正居中于行盒。折行与 measure 返回宽度仍用
/// 0.56em 估算（见 wrap::text_width），职责分离避免折行回归。family 用默认族
/// （对齐 Web 标准字体）；letter_spacing 由调用方在返回宽度上另加。
pub(crate) fn text_width_real(text: &str, size: f32) -> f32 {
    let key = (size.to_bits(), text.to_string());
    let cache = TEXT_WIDTH_CACHE.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Some(&w) = cache.lock().unwrap().get(&key) {
        return w;
    }
    let w = {
        let mutex = MEASURE_FONT_SYSTEM.get_or_init(|| {
            let mut fs = FontSystem::new();
            load_extra_fonts(&mut fs);
            Mutex::new(fs)
        });
        let mut fs = mutex.lock().unwrap();
        let mut b = Buffer::new(&mut fs, Metrics::new(size, size * 1.35));
        // 足够大的包裹宽度，保证单行不折行（advance 求和才是完整行宽）。
        b.set_size(Some(4096.0), Some(400.0));
        let attrs = Attrs::new().family(default_text_family());
        b.set_text(text, &attrs, Shaping::Advanced, None);
        b.shape_until_scroll(&mut fs, false);
        let mut total = 0.0f32;
        for run in b.layout_runs() {
            for g in run.glyphs {
                total += g.w;
            }
        }
        total
    };
    let mut cache = cache.lock().unwrap();
    // 缓存上限：虚拟列表等场景可能出现大量不同文本，超限清空（纯函数无副作用，
    // 仅损失一次重算），避免无界增长。
    const MAX_CACHE: usize = 4096;
    if cache.len() >= MAX_CACHE {
        cache.clear();
    }
    cache.insert(key, w);
    w
}

/// 对单行文本应用 CSS text-overflow:ellipsis。
///
/// 当单行文本真实宽度超过 max_width 时，截断为能放下的最长前缀并追加 "..."。
/// 用真实 advance（与绘制字形同源）逐字符累加定位截断点；省略号本身也占宽，
/// 需为其预留宽度。返回原文本（若无需截断）或截断后的 "前缀..."。
pub(crate) fn apply_ellipsis(
    text: &str,
    size: f32,
    max_width: f32,
    letter_spacing: f32,
) -> String {
    if max_width <= 0.0 || text.is_empty() {
        return text.to_string();
    }
    let full = text_width_real(text, size)
        + text.chars().count().saturating_sub(1) as f32 * letter_spacing;
    if full <= max_width + 0.5 {
        return text.to_string(); // 未溢出，无需省略
    }
    let ell = "...";
    let ell_w = text_width_real(ell, size); // 3 个点，无字间距
    let budget = (max_width - ell_w).max(0.0);
    let chars: Vec<char> = text.chars().collect();
    let mut w = 0.0f32;
    let mut take = 0usize;
    for (i, &ch) in chars.iter().enumerate() {
        let cw = text_width_real(&ch.to_string(), size)
            + if i > 0 { letter_spacing } else { 0.0 };
        if w + cw > budget + 0.5 {
            break;
        }
        w += cw;
        take = i + 1;
    }
    let mut out: String = chars[..take].iter().collect();
    out.push_str(ell);
    out
}

/// 应用 line-clamp：超过 max 行时截断到 max 行，末行追加省略号（对齐 Web）。
///
/// max=0 表示不限。末行用 apply_ellipsis 截断以容纳 "..."（用同一行宽预算）。
pub(crate) fn clamp_lines_with_ellipsis(
    lines: &mut Vec<String>,
    max: usize,
    size: f32,
    max_width: f32,
    letter_spacing: f32,
) {
    if max == 0 || lines.len() <= max {
        return;
    }
    lines.truncate(max);
    if let Some(last) = lines.last_mut() {
        // 末行留出省略号宽度：即使末行本身未超宽，也要截断一截给 "..."。
        let ell = "...";
        let ell_w = text_width_real(ell, size);
        let budget = (max_width - ell_w).max(0.0);
        let full = text_width_real(last, size);
        if full + ell_w > max_width + 0.5 {
            // 复用 apply_ellipsis 的截断逻辑，但预算用 budget（已扣省略号）。
            let chars: Vec<char> = last.chars().collect();
            let mut w = 0.0f32;
            let mut take = 0usize;
            for (i, &ch) in chars.iter().enumerate() {
                let cw = text_width_real(&ch.to_string(), size)
                    + if i > 0 { letter_spacing } else { 0.0 };
                if w + cw > budget + 0.5 {
                    break;
                }
                w += cw;
                take = i + 1;
            }
            let mut s: String = chars[..take].iter().collect();
            s.push_str(ell);
            *last = s;
        }
    }
}

/// 对一段文本做真实 shaping 并返回平均字符 advance。
fn shaping_advance(fs: &mut FontSystem, text: &str, family: Option<&str>, size: f32) -> f32 {
    let mut b = Buffer::new(fs, Metrics::new(size, size * 1.35));
    // 足够大的包裹宽度，保证单行不折行（advance 求和才是完整行宽）。
    b.set_size(Some(4096.0), Some(400.0));
    let attrs = match family {
        Some(f) => Attrs::new().family(Family::Name(f)),
        None => Attrs::new().family(default_text_family()),
    };
    b.set_text(text, &attrs, Shaping::Advanced, None);
    b.shape_until_scroll(fs, false);
    let mut total = 0.0f32;
    for run in b.layout_runs() {
        for g in run.glyphs {
            total += g.w; // cosmic-text 0.14：LayoutGlyph.w 即该字形的 advance 宽度
        }
    }
    total / text.chars().count().max(1) as f32
}

/// 一段文本里单个 grapheme cluster 的真实布局：原文字节区间 + 相对行起点的横向位置/宽度。
/// 由 cosmic-text shaping 直接产出，与绘制端字形同源——可用于「点到第几个字」的命中查询。
#[derive(Clone, Debug)]
pub struct ClusterAdvance {
    /// cluster 在原文中的字节起点。
    pub start: usize,
    /// cluster 在原文中的字节终点。
    pub end: usize,
    /// cluster 左边界（相对行起点的 x，像素）。
    pub x: f32,
    /// cluster 宽度（像素）。
    pub width: f32,
}

/// 从一份**已 shape 的 Buffer** 提取逐 grapheme cluster 的命中边界，按视觉行分组。
///
/// 关键：每个 layout_run（视觉行，软换行会把同一逻辑行拆成多条）的 glyph.x 都从
/// 行首 0 起算。若把所有行的 x 拼进一个数组，多行时 x 会在每行重置、不再单调，
/// cluster_pick_x 的上界二分随之失效。故按行拆分：每行单独一条 xs（行内单调），
/// 命中时先用点击 y 选中行、再在该行 xs 上二分。
///
/// 渲染层每帧已 shape 出 Buffer，这里零额外 shaping 顺带导出，保证命中与绘制同源。
/// cosmic-text 的 LayoutGlyph.start/end 是 cluster 在**整段文本**中的字节区间（粒度
/// =grapheme cluster，emoji/ZWJ/组合符归一个）；rune_cols 用它换算全局 rune 列，
/// 跨行天然连续，emoji 之后不会错位。
pub(crate) fn cluster_x_from_buffer(b: &Buffer, text: &str) -> ClusterHitTable {
    let mut lines: Vec<ClusterLine> = Vec::new();
    // 每个**逻辑行**（按 \n 切）在全文中的字节起点。cosmic-text 的 LayoutGlyph.start/end
    // 是相对本逻辑行的字节偏移（多行实测：第二行首 cluster 的 start 又从 0 起），加上
    // 该行基准即全局偏移。软换行把同一逻辑行拆成多个视觉 run 时它们共享同一 line_i，
    // 基准仍正确。单行时基准为 0，行为与旧实现一致。
    let mut line_bases: Vec<usize> = Vec::new();
    let mut acc = 0usize;
    for (i, seg) in text.split('\n').enumerate() {
        if i > 0 {
            acc += 1; // 跨过上一行的 \n
        }
        line_bases.push(acc);
        acc += seg.len();
    }
    for run in b.layout_runs() {
        let mut xs: Vec<f32> = Vec::new();
        let mut rune_cols: Vec<i32> = Vec::new();
        let mut last_range: Option<(usize, usize)> = None;
        let mut right = 0.0f32;
        let line_base = line_bases.get(run.line_i).copied().unwrap_or(0);
        for g in run.glyphs {
            if last_range != Some((g.start, g.end)) {
                // 新 cluster：记该行内左边界 + cluster 起始字节对应的**全局** rune 列。
                // core 的光标/选区用 rune 索引，emoji(ZWJ) 一个 cluster 占多 rune，
                // 故必须回传 rune 列而非 cluster 序号，否则 emoji 之后整体错位。
                xs.push(g.x);
                let byte_start = line_base.saturating_add(g.start as usize).min(text.len());
                rune_cols.push(text[..byte_start].chars().count() as i32);
                last_range = Some((g.start, g.end));
            }
            right = right.max(g.x + g.w);
        }
        if rune_cols.is_empty() {
            continue; // 空行（连续换行之间的空行）无字形，不产生命中表
        }
        // 末尾哨兵：该行总宽，供超界点击夹到行尾 cluster。
        xs.push(right);
        lines.push(ClusterLine {
            top: run.line_top,
            height: run.line_height,
            xs,
            rune_cols,
        });
    }
    ClusterHitTable { lines }
}

/// 一条视觉行的逐 cluster 命中表。
#[derive(Clone, Debug, Default)]
pub struct ClusterLine {
    /// 该行顶部相对 Buffer 顶部的 y 偏移（cosmic-text LayoutRun.line_top）。
    pub top: f32,
    /// 该行高度（cosmic-text LayoutRun.line_height）。
    pub height: f32,
    /// 行内 n 个 cluster 左边界 + 末尾行宽哨兵（n+1 项，行内单调递增，可二分）。
    pub xs: Vec<f32>,
    /// 每个 cluster 起始的**全局** rune 列（core 光标列单位，跨行连续）。
    pub rune_cols: Vec<i32>,
}

/// 一份文本的逐视觉行命中表：lines 按 layout_run 顺序自上而下。
#[derive(Clone, Debug, Default)]
pub struct ClusterHitTable {
    pub lines: Vec<ClusterLine>,
}

impl ClusterHitTable {
    /// 最大行宽（所有行 xs 末项的最大值），供命中阶段的整节点矩形宽度判断。
    pub fn max_width(&self) -> f32 {
        self.lines
            .iter()
            .fold(0.0f32, |m, l| m.max(l.xs.last().copied().unwrap_or(0.0)))
    }

    /// 表内总高（最后一行 top+height），供命中阶段判断；空表返回 0。
    pub fn total_height(&self) -> f32 {
        self.lines.last().map_or(0.0, |l| l.top + l.height)
    }

    /// 按 Buffer 内相对 y 选中视觉行：落在 [top, top+height) 的行；
    /// 恰好压在行间或超出时夹到最近行（上界查找，空表返回 None）。
    pub fn line_at_y(&self, y: f32) -> Option<&ClusterLine> {
        if self.lines.is_empty() {
            return None;
        }
        for line in &self.lines {
            if y < line.top + line.height {
                return Some(line);
            }
        }
        self.lines.last()
    }
}

/// 在 cluster 边界数组上查「点击 x 落在第几个 cluster」（字符边界语义，上界二分）。
/// 边界来自 cluster_x_from_buffer：前 n 项是 cluster 左边界，末项是总宽。
pub(crate) fn cluster_pick_x(bounds: &[f32], x: f32) -> usize {
    if bounds.len() <= 1 {
        return 0;
    }
    // 找最后一个 bounds[i] <= x 的 i（含末尾总宽槽），再夹到 [0, n-1]。
    // n 个 cluster 对应 bounds[0..n]（末项总宽是哨兵）。
    let n = bounds.len() - 1;
    let mut lo = 0usize;
    let mut hi = bounds.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if bounds[mid] <= x {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo.saturating_sub(1).min(n.saturating_sub(1))
}

/// 对一段文本做真实 shaping，产出每个 grapheme cluster 的位置与宽度表。
///
/// cosmic-text 的 LayoutGlyph.start/end 是 cluster 在原文中的字节区间，粒度即
/// grapheme cluster（emoji/ZWJ/组合符归为一个 cluster）。同一 cluster 可能由多个
/// 字形组成（如 emoji 序列），按 start/end 归并、累加其横向覆盖范围即可。
/// set_size 足够大保证单行不折行；返回顺序与文本顺序一致，x 单调递增。
pub(crate) fn cluster_advances(
    fs: &mut FontSystem,
    text: &str,
    family: Option<&str>,
    size: f32,
) -> Vec<ClusterAdvance> {
    let mut b = Buffer::new(fs, Metrics::new(size, size * 1.35));
    b.set_size(Some(4096.0), Some(400.0));
    let attrs = match family {
        Some(f) => Attrs::new().family(Family::Name(f)),
        None => Attrs::new().family(default_text_family()),
    };
    b.set_text(text, &attrs, Shaping::Advanced, None);
    b.shape_until_scroll(fs, false);

    let mut out: Vec<ClusterAdvance> = Vec::new();
    for run in b.layout_runs() {
        for g in run.glyphs {
            if let Some(last) = out.last_mut() {
                if last.start == g.start && last.end == g.end {
                    // 同一 cluster 的后续字形：把右边界扩到当前字形的 x+w。
                    last.width = (g.x + g.w) - last.x;
                    continue;
                }
            }
            out.push(ClusterAdvance {
                start: g.start,
                end: g.end,
                x: g.x,
                width: g.w,
            });
        }
    }
    out
}

/// 在逐 cluster 位置表里查「点击 x 落在第几个 cluster」（返回 cluster 序号）。
///
/// 语义按**字符边界**：x 落在 `[c.x, 下一 c.x)` 之间即命中该 cluster（即最后一个
/// `c.x <= x` 的 cluster）。不用「字符自身中点/最近中心」——混排下字符宽度差异极大
/// （实测 `i`=3.35px、`你`=13px），按中点会把点窄字墨迹右侧的点击错误归给宽邻居。
/// 表来自真实 shaping，故命中与绘制 100% 同源。x 在首字之前夹到 0，末尾之后夹到末尾。
pub(crate) fn cluster_pick(clusters: &[ClusterAdvance], x: f32) -> usize {
    if clusters.is_empty() {
        return 0;
    }
    // 二分找最后一个 x >= 其左边界的 cluster（上界二分）。
    let mut lo = 0usize;
    let mut hi = clusters.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if clusters[mid].x <= x {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    // lo 是第一个左边界 > x 的下标，命中它前一个。
    lo.saturating_sub(1)
}

/// 实测编辑器代码字体的 narrow/wide 平均 advance。
/// familyStack 是 CSS font-family 栈文本（与绘制端 parse_font_family 同一套解析）。
pub(crate) fn measure_advances(family_stack: &str, size: f32) -> (f32, f32) {
    let family = resolve_family_stack(family_stack);
    let mutex = MEASURE_FONT_SYSTEM.get_or_init(|| {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        Mutex::new(fs)
    });
    let mut fs = mutex.lock().unwrap();
    let n = shaping_advance(&mut fs, ADVANCE_NARROW_SAMPLE, family.as_deref(), size);
    let w = shaping_advance(&mut fs, ADVANCE_WIDE_SAMPLE, family.as_deref(), size);
    (n, w)
}

#[cfg(test)]
mod measure_tests {
    use super::*;

    #[test]
    fn line_clamp_limits_lines_and_marks_last() {
        let mut lines = vec!["aaaa".to_string(), "bbbb".to_string(), "cccc".to_string()];
        clamp_lines_with_ellipsis(&mut lines, 2, 16.0, 100.0, 0.0);
        // 未超宽（100px 放得下 "bbbb"）→ 截到 2 行，末行无省略号也允许（Web 仅在溢出时加）。
        assert_eq!(lines.len(), 2);
        // 超宽场景：末行追加省略号。
        let mut lines2 = vec!["abcdefghij".to_string(), "klmnopqrst".to_string(), "uvwxyz".to_string()];
        clamp_lines_with_ellipsis(&mut lines2, 2, 16.0, 50.0, 0.0);
        assert_eq!(lines2.len(), 2);
        assert!(lines2[1].ends_with("..."), "末行应带省略号, got {:?}", lines2[1]);
        // max=0 不限。
        let mut lines3 = vec!["a".to_string(), "b".to_string()];
        clamp_lines_with_ellipsis(&mut lines3, 0, 16.0, 10.0, 0.0);
        assert_eq!(lines3.len(), 2);
    }

    #[test]
    fn ellipsis_truncates_only_when_overflowing() {
        // 未溢出：原样返回。
        assert_eq!(apply_ellipsis("abc", 16.0, 100.0, 0.0), "abc");
        // 溢出：截断并追加 "..."，结果宽度不超过预算。
        let out = apply_ellipsis("abcdefghijklmnop", 16.0, 60.0, 0.0);
        assert!(out.ends_with("..."), "溢出应以省略号结尾, got {out}");
        assert!(out.len() < "abcdefghijklmnop".len(), "应截断");
        assert!(text_width_real(&out, 16.0) <= 60.5, "截断后应放得下, got {out}");
        // 省略号本身见不到开头之外的完整超长词。
        assert!(!out.starts_with("abcdefghijklmnop"));
    }

    /// 测量端与绘制端同源：narrow/wide 必须为正（字体库在无头环境也能加载），
    /// 且等宽字体栈下 ASCII/CJK advance 关系符合等宽渲染预期。
    #[test]
    fn measure_advances_positive_and_ordering() {
        let (n, w) = measure_advances("Consolas, 'JetBrains Mono', monospace", 13.0);
        assert!(n > 0.0, "narrow advance 应为正, got {n}");
        assert!(w > 0.0, "wide advance 应为正, got {w}");
        // CJK 全角在等宽族下通常 ≥ 单个 ASCII advance（DejaVu Sans Mono CJK 回退 2:1 或更宽）。
        assert!(w >= n, "CJK advance({w}) 不应小于 ASCII advance({n})");
    }

    /// 验证 demo：混合文本的逐 cluster 真实布局——边界连续覆盖原文，
    /// 且 ZWJ 家庭 emoji 归并为单一 cluster（光标不会切进字中间）。
    #[test]
    fn cluster_advances_cover_text_and_merge_zwj() {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        let text = "Hi你好👨‍👩‍👧!";
        let cs = cluster_advances(&mut fs, text, None, 13.0);
        assert_eq!(cs.len(), 6, "Hi / 你 / 好 / 家庭emoji / ! 共 6 个 cluster");

        // 边界连续：首个从 0 起，后一个起点接前一个终点，末个到原文末尾。
        assert_eq!(cs[0].start, 0);
        for w in cs.windows(2) {
            assert_eq!(w[1].start, w[0].end, "cluster 边界应连续无缝");
        }
        assert_eq!(cs.last().unwrap().end, text.len(), "末 cluster 应覆盖到原文末尾");

        // ZWJ 家庭 emoji（👨‍👩‍👧 = 3 人 + 2 ZWJ = 11 字节）归并为一个 cluster。
        let emoji = &cs[4];
        assert_eq!(emoji.end - emoji.start, 18, "家庭 emoji 的 ZWJ 序列应占 18 字节");
        assert!(emoji.width > 10.0, "emoji 应有可观宽度, got {}", emoji.width);

        // x 单调递增，且每个 cluster 宽度为正。
        for w in cs.windows(2) {
            assert!(w[1].x > w[0].x, "cluster x 应单调递增");
        }
        for c in &cs {
            assert!(c.width > 0.0, "cluster 宽度应为正");
        }
    }

    /// 验证 demo 核心：每个 cluster 的中点 x 用 cluster_pick 必须命中它自己。
    /// 这就是「点哪个字就是哪个字」——命中表与绘制同源，零估算误差。
    #[test]
    fn cluster_pick_hits_self_at_center() {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        // 比例字体（默认 SansSerif）+ 中英混排 + ZWJ emoji：最容易暴露两档估算错误。
        let text = "Hi你好👨‍👩‍👧!";
        let cs = cluster_advances(&mut fs, text, None, 13.0);
        assert_eq!(cs.len(), 6, "6 个 grapheme cluster");

        // 闭环：每个 cluster 的左边界 + 半像素都应命中自身（字符边界语义）。
        for (i, c) in cs.iter().enumerate() {
            let picked = cluster_pick(&cs, c.x + 0.5);
            assert_eq!(picked, i,
                "cluster[{i}]={:?} 起点命中了 {picked}", &text[c.start..c.end]);
        }

        // 边界：下个字起点前一点仍归自己；起点处归下一个；末尾超界夹到最后一个。
        assert_eq!(cluster_pick(&cs, cs[2].x - 0.5), 1, "「你」起点前一点应仍命中 i");
        assert_eq!(cluster_pick(&cs, cs[2].x + 0.5), 2, "「你」起点处应命中你");
        assert_eq!(cluster_pick(&cs, 9999.0), cs.len() - 1, "末尾超界夹到最后一个");

        // 反证旧两档估算的误差：用 narrow(7.15) 估算前两个 ASCII 的位置，
        // 到「你」之前累计误差 = (9.63+3.35) - 2*7.15 = -1.32px，且 i 本身差 3.8px。
        let narrow = cs[0].width; // H 的真实宽度
        let i_real = cs[1].width; // i 的真实宽度
        assert!((i_real - narrow).abs() > 3.0,
            "真实测量下 i({i_real}) 与 H({narrow}) 宽度差应显著，证明两档估算不可用");
    }

    /// 字级命中端到端：cluster_x_from_buffer → cluster_pick_x → rune_cols。
    /// 重点验证 emoji(ZWJ) 之后的字回传的是 rune 列而非 cluster 序号——
    /// "Hi你好👨‍👩‍👧!" 的 '!' 是第 5 个 cluster，但 rune 列是 9（emoji(ZWJ) 占 5 个 rune）。
    #[test]
    fn cluster_hit_returns_rune_col_after_emoji() {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        let text = "Hi你好👨‍👩‍👧!";
        let mut b = Buffer::new(&mut fs, Metrics::new(13.0, 13.0 * 1.35));
        b.set_size(Some(4096.0), Some(400.0));
        b.set_text(text, &Attrs::new().family(default_text_family()), Shaping::Advanced, None);
        b.shape_until_scroll(&mut fs, false);

        let table = cluster_x_from_buffer(&b, text);
        // 单行文本 → 恰好一个视觉行。
        assert_eq!(table.lines.len(), 1, "单行文本应只产生一条命中行");
        let line = &table.lines[0];
        // 6 个 cluster + 1 个末尾总宽哨兵。
        assert_eq!(line.xs.len(), 7);
        // rune 列：H=0, i=1, 你=2, 好=3, emoji=4(rune起点), !=9。
        // emoji 👨‍👩‍👧 = 5 个 rune（3 人 + 2 ZWJ），故 ! 在 rune 9，
        // 而它的 cluster 序号只是 5——正是必须回传 rune 列而非 cluster 序号的证据。
        assert_eq!(line.rune_cols, vec![0, 1, 2, 3, 4, 9],
            "rune_cols 应映射 cluster→rune 起点，emoji(ZWJ) 占 5 rune");

        let pick_rune = |x: f32| line.rune_cols[cluster_pick_x(&line.xs, x)];
        // 点击每个 cluster 起点，命中后经 rune_cols 得正确 rune 列。
        for (ci, &x) in line.xs[..line.xs.len() - 1].iter().enumerate() {
            assert_eq!(pick_rune(x + 0.5), line.rune_cols[ci],
                "cluster[{ci}] 命中 rune 列应自洽");
        }
        // emoji 区间内点击 → 落到 emoji 的 rune 起点 4（不切进字中间）。
        let emoji_x = (line.xs[4] + line.xs[5]) / 2.0;
        assert_eq!(pick_rune(emoji_x), 4, "emoji 中点应命中 rune 4");
        // '!' 起点处 → rune 9（emoji 占 5 rune，! 在其后）。
        assert_eq!(pick_rune(line.xs[5] + 0.5), 9, "! 应命中 rune 9");
    }

    /// 多行文本：命中表按视觉行拆分，每行 xs 单调、rune_cols 全局连续。
    /// 这是本轮修复的核心回归：旧实现把各行 x 拼成一个数组，多行时非单调、二分失效。
    #[test]
    fn cluster_hit_multiline_rows_are_monotonic_and_global_rune_cols() {
        let mut fs = FontSystem::new();
        load_extra_fonts(&mut fs);
        let text = "abc\ndef";
        let mut b = Buffer::new(&mut fs, Metrics::new(13.0, 20.0));
        b.set_size(Some(4096.0), Some(200.0)); // 宽到不触发软换行，只按 \n 分两行
        b.set_text(text, &Attrs::new().family(default_text_family()), Shaping::Advanced, None);
        b.shape_until_scroll(&mut fs, false);

        let table = cluster_x_from_buffer(&b, text);
        assert_eq!(table.lines.len(), 2, "两行文本应产生两条命中行");
        // 第 0 行 rune_cols 从 0 起（a=0,b=1,c=2）；第 1 行从 4 起（含 \n 的 1 rune：d=4）。
        assert_eq!(table.lines[0].rune_cols[0], 0);
        assert_eq!(table.lines[1].rune_cols[0], 4, "第二行 rune 列应跨 \\n 连续");
        // 每行 xs 必须单调递增（二分前提），旧实现拼接后此处会失败。
        for (i, line) in table.lines.iter().enumerate() {
            assert!(line.xs.windows(2).all(|w| w[0] <= w[1]),
                "第 {i} 行 xs 应单调递增: {:?}", line.xs);
        }
        // line_at_y 按 y 选行：行 0 落在 [0,20)、行 1 落在 [20,40)。
        assert_eq!(table.line_at_y(5.0).unwrap().rune_cols[0], 0);
        assert_eq!(table.line_at_y(25.0).unwrap().rune_cols[0], 4);

        // 端到端组合（与 hit_char_index 内部同构）：给定 (行内 x, y)，先按 y 选行、
        // 再在该行 xs 上二分，得全局 rune 列。点击第二行第 2 个字 'e' 应命中 rune 5，
        // 而非旧实现（混排二分）可能给到第一行的列。
        let hit = |x: f32, y: f32| -> i32 {
            let line = table.line_at_y(y).unwrap();
            let c = cluster_pick_x(&line.xs, x);
            line.rune_cols[c]
        };
        assert_eq!(hit(table.lines[1].xs[1] + 0.5, 25.0), 5,
            "第二行第 2 字 'e' 应命中全局 rune 5");
        assert_eq!(hit(table.lines[0].xs[2] + 0.5, 5.0), 2,
            "第一行第 3 字 'c' 应命中 rune 2");
    }

    /// 空栈（默认 SansSerif）也能测出正 advance；结果应与显式栈稳定一致（缓存复用）。
    #[test]
    fn measure_advances_default_family_and_stability() {
        let (n1, w1) = measure_advances("", 13.0);
        assert!(n1 > 0.0 && w1 > 0.0);
        let (n2, w2) = measure_advances("", 13.0);
        assert_eq!(n1, n2, "同参数重复调用应命中共享 FontSystem 缓存");
        assert_eq!(w1, w2);
    }

    fn mctx(text: &str, size: f32) -> TextMeasure {
        TextMeasure {
            text: text.into(),
            size,
            line_height: 0.0,
            nowrap: false,
            letter_spacing: 0.0,
            long_word_break: crate::wrap::LongWordBreak::Keep,
            line_clamp: 0,
            wrapped: Vec::new(),
        }
    }

    /// Issue 2：measure 必须把折行结果缓存进 context，供绘制端复用。
    /// 这样绘制端不再拿自身盒宽重折，杜绝"测量 1 行 / 绘制 2 行"的口径漂移。
    #[test]
    fn measure_text_caches_wrapped_lines() {
        use taffy::prelude::*;
        let known = Size::<Option<f32>> {
            width: None,
            height: None,
        };
        // avail.width 足够宽 → 1 行，wrapped 应缓存这 1 行。
        let mut c = mctx("GoX Counter", 18.0);
        let sz = measure_text(
            known,
            Size {
                width: AvailableSpace::Definite(464.0),
                height: AvailableSpace::Definite(640.0),
            },
            Some(&mut c),
        );
        assert_eq!(c.wrapped, vec!["GoX Counter".to_string()]);
        assert!((sz.width - 110.88).abs() < 0.01, "width={}", sz.width);
        assert!(
            sz.height > 0.0 && sz.height < 30.0,
            "单行高度, height={}",
            sz.height
        );

        // avail.width 收窄 → 2 行，wrapped 应随之更新（每次 measure 覆盖）。
        let mut c2 = mctx("GoX Counter", 18.0);
        let sz2 = measure_text(
            known,
            Size {
                width: AvailableSpace::Definite(70.0),
                height: AvailableSpace::Definite(640.0),
            },
            Some(&mut c2),
        );
        // word-break:normal（默认）：英文整词不硬断，"GoX"/"Counter" 各一行（2 行），
        // 与浏览器一致；旧版硬断长词口径才得 3 行。
        assert_eq!(c2.wrapped.len(), 2, "窄盒应折成多行（整词）");
        assert_eq!(c2.wrapped.concat(), "GoXCounter", "折行不得丢字符");
        assert!(sz2.height > sz.height, "多行高度应大于一行");
    }

    /// wrapped 与 nowrap 联动：pre/nowrap 不折行，缓存的也是单行原文。
    #[test]
    fn measure_text_caches_nowrap_single_line() {
        use taffy::prelude::*;
        let mut c = mctx("GoX Counter", 18.0);
        c.nowrap = true;
        measure_text(
            Size::<Option<f32>> {
                width: None,
                height: None,
            },
            Size {
                width: AvailableSpace::Definite(10.0),
                height: AvailableSpace::Definite(640.0),
            },
            Some(&mut c),
        );
        assert_eq!(
            c.wrapped,
            vec!["GoX Counter".to_string()],
            "nowrap 下极窄也单行"
        );
    }
}

// ---- 跨平台可执行文件查找（ffmpeg 等外部工具）----
//
// 历史 bug：video.rs / audio.rs 各写了一份 `which`，用 `path.split(':')` 拆 PATH、
// 且只找无后缀的 "ffmpeg"。Windows 上 PATH 用 ';' 分隔、可执行文件带 .exe，
// 导致即使把 ffmpeg 加进 PATH 也永远找不到。这里收敛为一份跨平台实现。

/// 在 PATH 里查找可执行文件，返回第一个命中的绝对路径；找不到返回 None。
///
/// - 用 `std::env::split_paths` 按平台分隔符拆分（Windows ';' / Unix ':'），
///   并正确处理 Windows 盘符、带空格/引号的目录，避免手写 split(':') 的坑。
/// - Windows 上按 PATHEXT 逐个尝试后缀（.EXE/.CMD/.BAT/.COM），原名带后缀时
///   不再重复追加；Unix/macOS 上 PATHEXT 为空，只尝试原名，行为与旧实现一致。
pub(crate) fn find_in_path(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    let pathext = std::env::var("PATHEXT").unwrap_or_default();
    let candidates = which_candidates(name, &pathext);
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for cand in &candidates {
            let p = dir.join(cand);
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// 定位 ffmpeg 可执行文件，按优先级返回第一个存在且可执行的路径：
///   1. FFMPEG_PATH 环境变量（用户/应用显式指定，最高优先）
///   2. 应用可执行文件同目录（随包携带的裁剪版 ffmpeg，实现"零配置"）
///   3. PATH 扫描（跨平台，见 find_in_path）
///
/// 返回值已是可直接交给 Command::new 的路径；都找不到时返回空串，调用方据此降级。
pub(crate) fn resolve_ffmpeg_bin() -> String {
    // 1. 显式环境变量。
    if let Some(p) = std::env::var("FFMPEG_PATH")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && std::path::Path::new(s).is_file())
    {
        return p;
    }
    // 2. 应用同目录的 ffmpeg（Windows 带 .exe）。随包携带时优先命中，
    //    彻底免去用户安装/配置 ffmpeg。
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Some(p) = find_in_dir(dir, "ffmpeg") {
                return p;
            }
        }
    }
    // 3. PATH。
    find_in_path("ffmpeg").unwrap_or_default()
}

/// 在指定目录里按 PATHEXT 候选名查找可执行文件，返回首个存在者的路径字符串。
/// 纯函数（只依赖目录参数），便于用临时目录做跨平台单测。
pub(crate) fn find_in_dir(dir: &std::path::Path, name: &str) -> Option<String> {
    let pathext = std::env::var("PATHEXT").unwrap_or_default();
    for cand in which_candidates(name, &pathext) {
        let p = dir.join(cand);
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}

/// 纯函数：给定命令名与 PATHEXT，列出待尝试的文件名（原名 + 平台后缀）。
/// 抽出为纯函数便于跨平台单测各平台行为（无需真的改本机 PATH/PATHEXT）。
pub(crate) fn which_candidates(name: &str, pathext: &str) -> Vec<String> {
    let mut out = vec![name.to_string()];
    let lower = name.to_ascii_lowercase();
    for ext in pathext.split(';').map(str::trim).filter(|e| !e.is_empty()) {
        // 原名已带该后缀（大小写不敏感）则不重复追加，避免 ffmpeg.exe.EXE。
        if lower.ends_with(&ext.to_ascii_lowercase()) {
            continue;
        }
        out.push(format!("{}{}", name, ext));
    }
    out
}

#[cfg(test)]
mod path_lookup_tests {
    use super::*;

    #[test]
    fn unix_pathext_empty_uses_name_only() {
        // Unix/macOS：PATHEXT 为空，只尝试原名，保持旧行为。
        assert_eq!(which_candidates("ffmpeg", ""), vec!["ffmpeg".to_string()]);
    }

    #[test]
    fn windows_pathext_appends_exe_and_others() {
        let got = which_candidates("ffmpeg", ".EXE;.CMD;.BAT;.COM");
        assert_eq!(
            got,
            vec![
                "ffmpeg".to_string(),
                "ffmpeg.EXE".to_string(),
                "ffmpeg.CMD".to_string(),
                "ffmpeg.BAT".to_string(),
                "ffmpeg.COM".to_string(),
            ]
        );
    }

    #[test]
    fn name_with_existing_suffix_not_duplicated() {
        // 原名已带 .exe（大小写不敏感）时不再追加同名后缀。
        let got = which_candidates("ffmpeg.exe", ".EXE;.CMD;.BAT;.COM");
        assert_eq!(got[0], "ffmpeg.exe".to_string());
        assert!(!got.iter().any(|c| c.eq("ffmpeg.exe.EXE")), "{:?}", got);
    }

    #[test]
    fn find_in_dir_locates_bundled_binary() {
        // 模拟「应用同目录随包携带的 ffmpeg」被找到。
        let tmp = std::env::temp_dir().join(format!("gx_ffmpeg_probe_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let fake = tmp.join("ffmpeg");
        std::fs::write(&fake, b"fake").unwrap();
        let found = find_in_dir(&tmp, "ffmpeg");
        assert_eq!(found.as_deref(), Some(fake.to_string_lossy().as_ref()));
        let _ = std::fs::remove_file(&fake);
        let _ = std::fs::remove_dir(&tmp);
    }
}
