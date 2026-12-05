//! Inspector 重绘闪烁（Paint flashing）：把最近发生重绘的节点区域闪成绿色并淡出。
//!
//! 设计契约（与 perf.rs 一致）：
//! - **默认关闭**：只有 `GX_INSPECT=1` 时构造 Tracker（发布路径为 None，热路径一次
//!   `is_none()` 判断）；即便构造了，内部 `enabled` 默认 false，需前端显式打开。
//! - **旁路**：diff 只读本帧 DisplayList（node_boxes / texts）与 Animator 采集的活跃
//!   节点集合，不触碰场景树、不改布局；唯一副作用是活跃闪烁期间置 `frame_dirty`
//!   请求几帧以完成淡出——不开开关时完全无副作用。
//! - **self-limiting**：闪烁块有寿命（600ms），过期即停；静止窗口淡出结束后自然恢复
//!   「无脏不绘制」，不会因调试功能引入常驻重绘。
//!
//! 重绘来源（三类）在重建帧里采集：
//!   1. 几何变化：node_boxes 里 nid 的 rect 相对上一帧发生位移/缩放；
//!   2. 内容变化：texts 里文本签名相对上一帧变化（定时器改文字等）；
//!   3. 活跃动画：Animator 本帧采样的 transition / animation 节点（opacity 动画不改 box）。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::paint::TextDraw;

/// 单块闪烁：显示盒（逻辑像素）+ 诞生时刻。
#[derive(Debug, Clone, PartialEq)]
pub struct Flash {
    pub rect: [f32; 4],
    pub born: Instant,
}

/// 一块要绘制的闪烁视觉（alpha 已按 age 衰减到 0..1）。纯数据，交给 render.rs 转 quad。
#[derive(Debug, Clone, PartialEq)]
pub struct FlashVisual {
    pub rect: [f32; 4],
    pub alpha: f32,
}

/// 重绘闪烁追踪器。仅 inspector 模式构造。
pub struct Tracker {
    /// 前端开关：默认关闭，只有用户打开「重绘闪烁」才做 diff。
    enabled: bool,
    /// 上一帧 node_boxes 快照：nid → [x,y,w,h]。
    prev_boxes: HashMap<u64, [f32; 4]>,
    /// 上一帧文本签名快照：text.id → 文本签名（文本 + 字号 + 颜色）。
    prev_texts: HashMap<u64, String>,
    /// 活跃闪烁块：nid → Flash（key 用 nid 使连续变化刷新同一块而非叠一堆）。
    flashes: HashMap<u64, Flash>,
}

impl Tracker {
    /// 闪烁寿命：600ms，足够人眼看清又不拖太久。
    pub const LIFETIME: Duration = Duration::from_millis(600);
    /// 起始不透明度（0..255）。
    pub const BASE_ALPHA: f32 = 96.0;
    /// 几何变化阈值（逻辑像素），过滤浮点抖动。
    const GEOM_EPS: f32 = 0.5;

    /// 仅在 `GX_INSPECT=1` 时启用。
    pub fn from_env() -> Option<Self> {
        if std::env::var_os("GX_INSPECT").is_some() {
            Some(Self::new())
        } else {
            None
        }
    }

    fn new() -> Self {
        Self {
            enabled: false,
            prev_boxes: HashMap::new(),
            prev_texts: HashMap::new(),
            flashes: HashMap::new(),
        }
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            // 关闭即清空，下一帧不再画残留闪烁。
            self.flashes.clear();
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// 是否有未过期的闪烁块，供 prepare() 决定是否请求重绘以驱动淡出。
    pub fn has_active(&self, now: Instant) -> bool {
        self.flashes
            .values()
            .any(|f| now.duration_since(f.born) < Self::LIFETIME)
    }

    /// 采集一帧的重绘节点并刷新闪烁块。仅在重建帧、且 enabled 时由 render.rs 调用。
    ///
    /// - `boxes`：本帧 node_boxes（x,y,w,h,nid）。
    /// - `texts`：本帧文本绘制列表。
    /// - `anim_nodes`：本帧活跃动画节点 nid 集合。
    /// - `now`：本帧时刻。
    pub fn diff(
        &mut self,
        boxes: &[(f32, f32, f32, f32, u64)],
        texts: &[TextDraw],
        anim_nodes: &std::collections::HashSet<u64>,
        now: Instant,
    ) {
        if !self.enabled {
            return;
        }
        // 新快照：nid → rect。
        let mut new_boxes: HashMap<u64, [f32; 4]> = HashMap::with_capacity(boxes.len());
        for &(x, y, w, h, nid) in boxes {
            new_boxes.insert(nid, [x, y, w, h]);
        }
        // 1. 几何变化 / 新增节点。
        for (&nid, &rect) in &new_boxes {
            let changed = match self.prev_boxes.get(&nid) {
                None => true,
                Some(&old) => rect
                    .iter()
                    .zip(old.iter())
                    .any(|(a, b)| (a - b).abs() > Self::GEOM_EPS),
            };
            if changed {
                self.flash(nid, rect, now);
            }
        }
        // 消失的节点：用上一帧 rect 闪一下，标记「这里被移除/重排」。
        // 先收集再处理，避免遍历 prev_boxes 的不可变借用与 self.flash 可变借用冲突。
        let gone: Vec<(u64, [f32; 4])> = self.prev_boxes
            .iter()
            .filter(|(nid, _)| !new_boxes.contains_key(*nid))
            .map(|(&nid, &old)| (nid, old))
            .collect();
        for (nid, old) in gone {
            self.flash(nid, old, now);
        }
        // 2. 文本内容变化。
        let mut new_texts: HashMap<u64, String> = HashMap::with_capacity(texts.len());
        for t in texts {
            let sig = text_signature(t);
            new_texts.insert(t.id, sig.clone());
            let changed = self.prev_texts.get(&t.id).map(|s| s != &sig).unwrap_or(true);
            if changed {
                // 优先用该文本节点自身的显示盒；没有则跳过（纯装饰文本不值得闪）。
                if let Some(&rect) = new_boxes.get(&t.id) {
                    self.flash(t.id, rect, now);
                }
            }
        }
        // 3. 活跃动画节点：opacity/color 动画不改 box，靠 Animator 采集。
        for &nid in anim_nodes {
            if let Some(&rect) = new_boxes.get(&nid) {
                self.flash(nid, rect, now);
            }
        }
        // 更新快照 + 清理过期闪烁（防止 nid 变化导致 flashes 无限增长）。
        self.prev_boxes = new_boxes;
        self.prev_texts = new_texts;
        self.flashes
            .retain(|_, f| now.duration_since(f.born) < Self::LIFETIME);
    }

    fn flash(&mut self, nid: u64, rect: [f32; 4], now: Instant) {
        // 已存在则刷新诞生时刻（持续重绘保持高亮），否则新建。
        self.flashes.entry(nid).and_modify(|f| {
            f.rect = rect;
            f.born = now;
        }).or_insert(Flash { rect, born: now });
    }

    /// 计算当前应绘制的闪烁视觉（alpha 线性淡出）。纯只读。
    pub fn visuals(&self, now: Instant) -> Vec<FlashVisual> {
        let mut out = Vec::with_capacity(self.flashes.len());
        for f in self.flashes.values() {
            let age = now.duration_since(f.born);
            if age >= Self::LIFETIME {
                continue;
            }
            let remain = 1.0 - age.as_secs_f32() / Self::LIFETIME.as_secs_f32();
            out.push(FlashVisual {
                rect: f.rect,
                alpha: Self::BASE_ALPHA * remain,
            });
        }
        out
    }
}

/// 文本签名：影响视觉输出且会触发重绘的字段。数值字段量化以过滤抖动。
fn text_signature(t: &TextDraw) -> String {
    format!(
        "{}|{}|{}|{}|{}",
        t.text, t.size as u32, t.color.0, t.color.1, t.color.2
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: u64, s: &str) -> TextDraw {
        TextDraw {
            id,
            text: s.into(),
            x: 0.0,
            y: 0.0,
            size: 14.0,
            color: (255, 255, 255),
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
            covered: Vec::new(),
            cover_rects: Vec::new(),
        }
    }

    #[test]
    fn disabled_by_default_and_from_env_semantics() {
        let mut r = Tracker::new();
        assert!(!r.enabled());
        let t0 = Instant::now();
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 1)], &[], &Default::default(), t0);
        // 关闭时 diff 不写快照也不闪。
        assert!(r.flashes.is_empty());
        assert!(r.prev_boxes.is_empty());
    }

    #[test]
    fn new_and_moved_nodes_flash() {
        let mut r = Tracker::new();
        r.set_enabled(true);
        let t0 = Instant::now();
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 1)], &[], &Default::default(), t0);
        assert_eq!(r.flashes.len(), 1, "新增节点应闪");
        // 同位置同帧再次 diff：无新变化，仍只有 1 块（刷新）。
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 1)], &[], &Default::default(), t0);
        assert_eq!(r.flashes.len(), 1);
        // 位置移动：闪同一 nid，仍是 1 块，rect 更新。
        r.diff(&[(50.0, 0.0, 10.0, 10.0, 1)], &[], &Default::default(), t0);
        assert_eq!(r.flashes.len(), 1);
        assert_eq!(r.flashes[&1].rect, [50.0, 0.0, 10.0, 10.0]);
    }

    #[test]
    fn removed_node_flashes_old_rect() {
        let mut r = Tracker::new();
        r.set_enabled(true);
        let t0 = Instant::now();
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 7)], &[], &Default::default(), t0);
        r.flashes.clear(); // 模拟只看「本次变化」
        r.diff(&[], &[], &Default::default(), t0);
        assert!(r.flashes.contains_key(&7), "移除的节点应用旧盒闪一下");
        assert_eq!(r.flashes[&7].rect, [0.0, 0.0, 10.0, 10.0]);
    }

    #[test]
    fn text_change_flashes_own_box() {
        let mut r = Tracker::new();
        r.set_enabled(true);
        let t0 = Instant::now();
        r.diff(&[(0.0, 0.0, 80.0, 20.0, 9)], &[text(9, "hello")], &Default::default(), t0);
        r.flashes.clear();
        // 文本变了，box 未变：仍应闪文本节点盒。
        r.diff(&[(0.0, 0.0, 80.0, 20.0, 9)], &[text(9, "world")], &Default::default(), t0);
        assert!(r.flashes.contains_key(&9));
    }

    #[test]
    fn anim_node_flashes_even_without_geom_change() {
        let mut r = Tracker::new();
        r.set_enabled(true);
        let t0 = Instant::now();
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 3)], &[], &Default::default(), t0);
        r.flashes.clear();
        let mut anim = std::collections::HashSet::new();
        anim.insert(3u64);
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 3)], &[], &anim, t0);
        assert!(r.flashes.contains_key(&3), "opacity 动画节点应闪");
    }

    #[test]
    fn visuals_fade_and_expire() {
        let mut r = Tracker::new();
        r.set_enabled(true);
        let t0 = Instant::now();
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 1)], &[], &Default::default(), t0);
        assert!(r.has_active(t0));
        let v0 = r.visuals(t0);
        assert_eq!(v0.len(), 1);
        assert!(v0[0].alpha > 0.0);
        // 过半寿命：alpha 约减半。
        let vh = r.visuals(t0 + Tracker::LIFETIME / 2);
        assert!(vh[0].alpha < v0[0].alpha && vh[0].alpha > 0.0);
        // 超过寿命：无视觉、不再活跃。
        let t1 = t0 + Tracker::LIFETIME + Duration::from_millis(1);
        assert!(r.visuals(t1).is_empty());
        assert!(!r.has_active(t1));
    }

    #[test]
    fn set_enabled_false_clears_flashes() {
        let mut r = Tracker::new();
        r.set_enabled(true);
        let t0 = Instant::now();
        r.diff(&[(0.0, 0.0, 10.0, 10.0, 1)], &[], &Default::default(), t0);
        assert_eq!(r.flashes.len(), 1);
        r.set_enabled(false);
        assert!(r.flashes.is_empty());
    }
}
