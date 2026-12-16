//! 文本折行核心：测量端（Taffy measure）与绘制端（glyphon）共用的唯一断行口径。
//!
//! 两端必须用**同一个**折行函数与字符宽度估算，否则测量出的行数/高度与绘制
//! 实际行数不一致——表现为文字重叠或盒子高度错位。断行规则对齐浏览器
//! （UAX #14 简化版）：CJK/全角逐字可断、英文按空白断、标点避头尾。
//!
//! 字符宽度口径沿用项目既有约定（selection/measure/text-align 同口径）：
//! ASCII 0.56em、其它（CJK/全角）1em。这是估算而非字体真实 advance——
//! 用户要的"对齐浏览器"指断行规则，不是像素级 advance；三端统一用此口径。
//!
//! ## 行数一致性（Issue 2 根治）
//! 仅"共用折行函数"还不够：measure 端按 Taffy 传入的 `avail.width` 折行，
//! 绘制端若拿文本自身布局盒宽重折，两者一旦有分数像素差（实测 0.88px），
//! 就会出现"测量 1 行 / 绘制 2 行"，第二行落在分配高度外被裁剪、整段文字
//! 静默消失。根治办法是 `measure_text` 把折行结果缓存进 `TextMeasure` context，
//! 绘制端经 `resolve_wrap_lines` 优先复用同一份结果（`avail.width` 口径），
//! 缓存缺失时才按盒宽兜底。layout 签名含文本/可用宽，缓存命中时 context 新鲜。

/// 单字符宽度（em 倍数）：ASCII 0.56，其它 1.0。全链路统一口径。
#[inline]
pub(crate) fn char_width_em(ch: char) -> f32 {
    if ch.is_ascii() { 0.56 } else { 1.0 }
}

/// 一段文本的估算宽度（像素）。折行判定、measure 返回宽度、selection 共用。
///
/// 口径：ASCII 0.56em、其它 1em。这是**断行/布局口径**，必须与 wrap_line 逐字符
/// 累加一致，否则真实宽度（常窄于估算）当 avail.width 传入时会误折行。
/// text-align 的字形居中定位另用 `text_width_real`（真实 advance，与绘制字形同源）。
pub(crate) fn text_width(text: &str, size: f32) -> f32 {
    text.chars().map(char_width_em).sum::<f32>() * size
}

/// 一段文本的真实 advance 宽度（像素）。仅用于 text-align 单行居中/右对齐定位。
///
/// 由 util.rs 进程级 FontSystem 真实 shaping（默认族对齐 Web 标准字体），与绘制
/// 端字形同源，让文本墨迹真正居中于行盒（旧估算口径会使字形偏移数像素）。
pub(crate) fn text_width_real(text: &str, size: f32) -> f32 {
    crate::util::text_width_real(text, size)
}

/// 该字符是否允许在其**后**断行（CJK/全角/假名/ Hangul）。
/// 覆盖常用 CJK 统一表意文字、全角标点、平假名/片假名、韩文音节。
#[inline]
fn can_break_after(ch: char) -> bool {
    matches!(ch,
        '\u{2E80}'..='\u{2EFF}'   // CJK 部首补充
        | '\u{3000}'..='\u{303F}'  // CJK 标点（含、。，）
        | '\u{3040}'..='\u{30FF}'  // 平假名/片假名
        | '\u{3100}'..='\u{312F}'  // 注音
        | '\u{3400}'..='\u{4DBF}'  // CJK 扩展 A
        | '\u{4E00}'..='\u{9FFF}'  // CJK 统一表意
        | '\u{AC00}'..='\u{D7AF}'  // Hangul 音节
        | '\u{F900}'..='\u{FAFF}'  // CJK 兼容表意
        | '\u{FE10}'..='\u{FE6F}'  // CJK 兼容形式
        | '\u{FF00}'..='\u{FFEF}'  // 全角/半角形式
    )
}

/// 行首禁止字符（闭括号、逗号句号、百分号等）——不能把它们甩到下一行行首。
#[inline]
fn no_line_start(ch: char) -> bool {
    matches!(ch,
        ')' | ']' | '}' | '>' | '」' | '』' | '）' | '】' | '》'
        | ',' | '.' | ';' | ':' | '!' | '?' | '，' | '。' | '；'
        | '：' | '！' | '？' | '、' | '%' | '℃' | '‰'
    )
}

/// 行尾禁止字符（开括号等）——不能把它们留在上一行行尾。
#[inline]
fn no_line_end(ch: char) -> bool {
    matches!(ch, '(' | '[' | '{' | '<' | '「' | '『' | '（' | '【' | '《')
}

/// 超长英文单词在行宽不足时是否允许逐字符硬断。
///
/// 对齐 CSS：`word-break:break-all` 与 `overflow-wrap:break-word|anywhere` 允许
/// 硬断；默认 `word-break:normal` + `overflow-wrap:normal` 时整词溢出不折行
/// （浏览器实测）。CJK 逐字断走独立的 `can_break_after`，不受此开关影响。
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub(crate) enum LongWordBreak {
    /// 超长英文词不硬断，整词成一行（CSS 默认 word-break:normal）。
    #[default]
    Keep,
    /// 超长英文词在任意字符处硬断（break-all / overflow-wrap:break-word）。
    Break,
}

/// 把（已按 white-space 折叠的）文本按可用宽度折成若干行。
///
/// - `max_width <= 0` 或 `nowrap=true`：不自动折行，只按显式 `\n` 切分。
/// - 断行规则：CJK 逐字可断、英文按空白断；标点避头尾（闭标点不居行首、
///   开括号不居行尾）；超长英文词按 `long_word_break` 决定是否硬断。
/// - 返回的每行都不含 `\n`；入参 `\n` 一律作为硬换行保留。
pub(crate) fn wrap_text(
    text: &str,
    size: f32,
    max_width: f32,
    nowrap: bool,
    long_word_break: LongWordBreak,
) -> Vec<String> {
    // 空文本 0 行：空 dynChild（如 form-field-error 无错误时）不应占一行
    // 行盒，否则每个空错误槽都多出 1.35×size 的隐形高度（CSS 空元素语义
    // 高度为 0；GPUI 端空文本节点高度为 0，此前两端不一致，widget-showcase
    // 的 Form 卡实测偏差 -16px/槽）。
    if text.is_empty() {
        return Vec::new();
    }
    let wrap = !nowrap && max_width > 0.0;
    let mut out = Vec::new();
    for hard_line in text.split('\n') {
        if !wrap {
            out.push(hard_line.to_string());
            continue;
        }
        out.extend(wrap_line(hard_line, size, max_width, long_word_break));
    }
    out
}

/// 绘制端折行解析：优先复用 measure 阶段缓存的折行结果（按 avail.width），
/// 与测量端同源；仅在缓存缺失（如 known 尺寸 early-return 路径）时按盒宽重折。
///
/// Issue 2 根治：绘制端旧实现无条件用文本自身盒宽重折，一旦与 measure 的
/// avail.width 口径不同（实测差 0.88px），测量说 1 行、绘制折 2 行，第二行
/// 溢出分配高度被裁剪 → 整段文字静默消失。
///
/// - `measured`：`Option<(cached_lines, cached_nowrap)>`，来自文本节点的
///   TextMeasure context。
/// - `text`/`size`/`box_width`/`nowrap`：兜底按盒宽重折的参数。
pub(crate) fn resolve_wrap_lines(
    measured: Option<(&[String], bool)>,
    text: &str,
    size: f32,
    box_width: f32,
    nowrap: bool,
    long_word_break: LongWordBreak,
) -> Vec<String> {
    if let Some((cached, cached_nowrap)) = measured {
        // 缓存有效：非空且 nowrap 口径一致（避免继承链变化导致误用）。
        if !cached.is_empty() && cached_nowrap == nowrap {
            return cached.to_vec();
        }
    }
    wrap_text(text, size, box_width, nowrap, long_word_break)
}

/// 对单个硬行做宽度折行。贪心累加字符，在最后一个合法断点处切分。
///
/// 行尾空白按 CSS 规则丢弃（不占宽、不成行）；断点分两类：空格后（英文按词）
/// 与 CJK 字符后（逐字）；禁则处理让闭标点跟随前文、开括号跟随后文。
fn wrap_line(line: &str, size: f32, max_width: f32, long_word_break: LongWordBreak) -> Vec<String> {
    if line.is_empty() {
        return vec![String::new()];
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;

    while start < chars.len() {
        let mut width = 0.0f32;
        let mut i = start;
        // 合法断点：下一个字符从这里开始。空格断点记在空格「之前」（跳过空格）。
        let mut last_break: Option<usize> = None;
        let mut cut = None;

        while i < chars.len() {
            let ch = chars[i];
            let cw = char_width_em(ch) * size;

            // ULP 容差：measure 端按 (Σem)×size 一次求和，本函数逐字符 += cw，
            // 同一文本两条浮点路径在末位可能差 1 ULP——不加容差会把恰好填满
            // 行宽的最后一个字符挤到下一行（实测踩坑："CLEAR"→"CLEA\nR"）。
            if width + cw > max_width + 0.001 && i > start {
                // 超宽：优先用合法断点；无断点则是超长英文词——
                // Keep 时整词成一行（不切，浏览器 word-break:normal 溢出行为），
                // Break 时在 i 处逐字硬断（break-all / overflow-wrap:break-word）。
                if let Some(b) = last_break.filter(|&b| b > start) {
                    cut = Some(b);
                } else if long_word_break == LongWordBreak::Break {
                    cut = Some(i);
                }
                // Keep 且无断点：cut 保持 None → 剩余整词成一行。
                break;
            }

            if ch == ' ' {
                // 空格是断点：下一行从空格之后的第一个非空格开始。
                let mut j = i + 1;
                while j < chars.len() && chars[j] == ' ' {
                    j += 1;
                }
                last_break = Some(j);
                // 空格宽度计入当前行（浏览器行尾空格折叠为 0，但这里保守计入，
                // 因为 max_width 已含余量；末行不留空格）。
            } else if can_break_after(ch) {
                last_break = Some(i + 1);
            }

            width += cw;
            i += 1;
        }

        let at_end = i >= chars.len();
        let cut = match cut {
            Some(c) => adjust_break(&chars, start, c, at_end),
            None => chars.len(), // 未超宽：剩余全部一行
        };
        if cut > start {
            let seg: String = chars[start..cut].iter().collect();
            out.push(seg.trim_end_matches(' ').to_string());
        }
        start = cut;
        // 跳过断点后的连续空格（下一行不应以空格开头）。
        while start < chars.len() && chars[start] == ' ' {
            start += 1;
        }
        if at_end || cut >= chars.len() {
            break;
        }
    }
    out
}

/// 标点避头尾：把切点从非法位置挪到合法位置。
/// - 下一行首字符是闭标点（禁则行首）→ 把它留在当前行（切点右移）。
/// - 当前行尾字符是开括号（禁则行尾）→ 把它挪到下一行（切点左移）。
fn adjust_break(chars: &[char], start: usize, cut: usize, at_end: bool) -> usize {
    if at_end {
        return cut;
    }
    let mut c = cut;
    if c < chars.len() && no_line_start(chars[c]) && c + 1 <= chars.len() {
        c += 1;
    }
    if c > start && no_line_end(chars[c - 1]) {
        c -= 1;
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(text: &str, size: f32, max: f32) -> Vec<String> {
        wrap_text(text, size, max, false, LongWordBreak::Break)
    }

    #[test]
    fn explicit_newline_always_splits() {
        assert_eq!(w("a\nb", 10.0, 0.0), vec!["a", "b"]);
        assert_eq!(wrap_text("a\nb", 10.0, 1000.0, true, LongWordBreak::Break), vec!["a", "b"]);
        assert_eq!(w("a\n\nb", 10.0, 0.0), vec!["a", "", "b"]);
    }

    #[test]
    fn nowrap_keeps_single_line() {
        assert_eq!(wrap_text("a b c", 10.0, 1.0, true, LongWordBreak::Break), vec!["a b c"]);
        assert_eq!(w("a b c", 10.0, 0.0), vec!["a b c"]);
    }

    #[test]
    fn long_word_break_matches_css_semantics() {
        // 超长英文词：Keep(word-break:normal) 整词一行；Break(break-all/break-word) 逐字断。
        let text = "abcdefghij";
        let keep = wrap_text(text, 10.0, 40.0, false, LongWordBreak::Keep);
        let brk = wrap_text(text, 10.0, 40.0, false, LongWordBreak::Break);
        assert_eq!(keep, vec!["abcdefghij"], "normal 时长词不硬断");
        assert!(brk.len() > 1, "break-all/break-word 时长词逐字断成多行");
        assert_eq!(brk.join(""), text, "硬断不丢字符");
        // CJK 逐字断不受 long_word_break 影响（Keep 也应折行）。
        let cjk = wrap_text("中文测试文字", 10.0, 25.0, false, LongWordBreak::Keep);
        assert!(cjk.len() > 1, "CJK 在 Keep 下仍逐字折行");
    }

    #[test]
    fn ascii_wraps_at_spaces() {
        // 每字符 0.56*10=5.6px；max=12 → 每行放 2 个字符(11.2)。
        let lines = w("aa bb cc", 10.0, 12.0);
        assert_eq!(lines, vec!["aa", "bb", "cc"], "英文按空格断，实际 {lines:?}");
    }

    #[test]
    fn long_word_breaks_by_char() {
        // 超长无空格英文单词退化为逐字断。
        let lines = w("abcdef", 10.0, 12.0);
        assert!(lines.len() > 1, "长单词应被逐字断行");
        assert_eq!(lines.concat(), "abcdef", "不得丢字符");
    }

    #[test]
    fn cjk_wraps_per_char() {
        // CJK 每字 1em=10px；max=25 → 每行 2 字。
        let lines = w("中文测试文本", 10.0, 25.0);
        assert_eq!(lines, vec!["中文", "测试", "文本"], "CJK 逐字断，实际 {lines:?}");
    }

    #[test]
    fn no_lone_closing_punctuation_at_line_start() {
        // 闭括号不应被甩到下一行行首。
        let lines = w("你好世界）", 10.0, 40.0);
        assert!(!lines.iter().any(|l| l.starts_with('）')), "闭标点不得居行首: {lines:?}");
    }

    #[test]
    fn no_lone_open_punctuation_at_line_end() {
        let lines = w("（你好世界", 10.0, 25.0);
        assert!(!lines.iter().any(|l| l.ends_with('（')), "开括号不得居行尾: {lines:?}");
    }

    #[test]
    fn mixed_cjk_ascii() {
        let lines = w("hello 世界", 10.0, 30.0);
        assert_eq!(lines.concat().replace(' ', ""), "hello世界", "混合文本不得丢字符");
    }

    #[test]
    fn width_and_char_width_shared_caliber() {
        // 折行/measure 口径不变：断行位置与 measure 返回宽度仍用 0.56em 估算，
        // 与 text-align 的 text_width_real（真实 advance）职责分离。
        assert_eq!(char_width_em('a'), 0.56);
        assert_eq!(char_width_em('中'), 1.0);
        assert!((text_width("abc", 10.0) - 16.8).abs() < 0.01);
    }

    #[test]
    fn text_width_real_uses_true_advance_and_caches() {
        // text-align 定位用真实字体 advance（默认族与绘制同源），而非 0.56em
        // 估算。两者数值不同即可证明走的是真实 shaping；不锁定宽窄方向——
        // 方向随字体而变（Liberation Serif 窄于估算，Noto Sans 的 abcd 略宽）。
        let real = text_width_real("abcd", 16.0);
        let est = text_width("abcd", 16.0);
        assert!(real > 0.0, "真实 advance 应为正");
        assert!(
            (real - est).abs() > 0.05,
            "真实宽应区别于 0.56em 估算: real={real} est={est}"
        );
        assert_eq!(real, text_width_real("abcd", 16.0), "缓存应保证结果稳定");
    }

    /// Issue 2 核心回归：绘制端必须优先复用 measure 缓存，哪怕按盒宽重折会
    /// 得到不同行数。下面盒宽 110 时按盒宽重折 "GoX Counter" 会得 2 行
    /// （估算宽 110.88 > 110），但 measure 缓存的 1 行才是正确口径——
    /// 缓存存在时应采纳 1 行，杜绝"测量 1 行/绘制 2 行"导致裁剪。
    #[test]
    fn resolve_wrap_prefers_measured_cache() {
        // 负对照：无缓存时按盒宽 110 重折 → 2 行（这正是 bug 表现）。
        let by_box = resolve_wrap_lines(None, "GoX Counter", 18.0, 110.0, false, LongWordBreak::Break);
        assert_eq!(
            by_box,
            vec!["GoX".to_string(), "Counter".to_string()],
            "按 110 盒宽重折应得 2 行（bug 触发条件）"
        );

        // 有 measure 缓存（按 avail 折的 1 行）→ 必须采纳，不再重折。
        let cached = vec!["GoX Counter".to_string()];
        let resolved =
            resolve_wrap_lines(Some((&cached, false)), "GoX Counter", 18.0, 110.0, false, LongWordBreak::Break);
        assert_eq!(resolved, cached, "缓存存在时应原样复用 measure 的折行结果");
        assert_eq!(resolved.len(), 1, "采纳缓存后保持 1 行，不会被裁剪");
    }

    /// 缓存缺失（early-return 路径）时兜底按盒宽重折，保持旧行为。
    #[test]
    fn resolve_wrap_falls_back_when_no_cache() {
        let resolved = resolve_wrap_lines(None, "GoX Counter", 18.0, 464.0, false, LongWordBreak::Break);
        assert_eq!(resolved, vec!["GoX Counter".to_string()], "宽盒兜底仍 1 行");
    }

    /// nowrap 口径不一致时不得误用缓存（继承链变化的边界保护）。
    #[test]
    fn resolve_wrap_rejects_stale_nowrap_cache() {
        let cached = vec!["GoX Counter".to_string()];
        // 缓存 nowrap=true 但当前 nowrap=false → 口径不符，回退按盒宽重折。
        let resolved = resolve_wrap_lines(Some((&cached, true)), "GoX Counter", 18.0, 110.0, false, LongWordBreak::Break);
        assert_eq!(
            resolved,
            vec!["GoX".to_string(), "Counter".to_string()],
            "nowrap 口径不一致时应弃用缓存"
        );
    }
}
