//! Inspector 蒙层：在渲染后端内部叠加的"元素检查"图层（纯几何，零 GPU 依赖）。
//!
//! 设计要点：
//!   - 坐标直接来自运行时场景树的显示盒（display_node_boxes），天然对齐
//!     hiDPI / 缩放 / 布局回流，无需 inspector 侧做坐标映射。
//!   - "挖空选中区"用四条矩形围出环形暗化带（上/下/左/右），GPU quad 无布尔
//!     减法，这样比整窗覆盖再挖洞更稳，也天然支持圆角描边。
//!   - 输出为纯数据 OverlayPrim，由 render.rs 转成 GpuFrame.quad() 与 FrameText。
//!     几何计算独立成纯函数，便于单元测试锁定层级/裁切/标签位置契约。
//!
//! 生命周期：InspectorState 由 FFI 设置/清除；inspector 进程断开连接时 Go 侧
//! 调 clear，下一帧起不再产出任何蒙层图元，蒙层自动消失。

/// 蒙层目标：要高亮的节点显示盒 + 标识文本。
#[derive(Debug, Clone, PartialEq)]
pub struct InspectorTarget {
    /// 节点稳定 id（运行时 scene.NodeID 字符串）。
    pub node_id: String,
    /// 节点的实时显示盒 [x, y, w, h]，逻辑像素（未乘 scale）。
    pub rect: [f32; 4],
    /// 标签文本（如 "div#buyBtn 160×48"），空则不画标签。
    pub label: String,
    /// 是否画出裁剪盒虚线（预留，当前画实线边框）。
    pub show_clip: bool,
}

/// 蒙层输出的单个图元（与 GPU 无关）。
#[derive(Debug, Clone, PartialEq)]
pub enum OverlayPrim {
    /// 纯色矩形 [x, y, w, h] + RGBA(0..255) + 圆角 + 描边宽度。
    Quad {
        rect: [f32; 4],
        color: [f32; 4],
        radius: f32,
        border: f32,
    },
    /// 文本标签：锚点 [x, y]、文本、字号、颜色。
    Text {
        x: f32,
        y: f32,
        text: String,
        size: f32,
        color: [f32; 4],
    },
}

/// 视觉常量（集中于此便于统一调风格）。
pub mod style {
    /// 暗化色（深蓝黑，半透明）。选中区通过环形四块透出，不被压暗。
    pub const DIM: [f32; 4] = [15.0, 23.0, 42.0, 118.0]; // rgba(15,23,42,0.46)
    /// 高亮描边色（GoX 青，醒目）。
    pub const STROKE: [f32; 4] = [34.0, 211.0, 238.0, 255.0]; // #22d3ee
    /// 四角标色（暖橙，与描边对比）。
    pub const CORNER: [f32; 4] = [251.0, 146.0, 60.0, 255.0]; // #fb923c
    /// 标签底色（深底）。
    pub const LABEL_BG: [f32; 4] = [2.0, 6.0, 23.0, 235.0]; // #020617
    /// 标签文字色。
    pub const LABEL_FG: [f32; 4] = [224.0, 242.0, 254.0, 255.0]; // #e0f2fe
    /// 描边宽度（逻辑像素）。
    pub const STROKE_W: f32 = 2.0;
    /// 四角标边长。
    pub const CORNER_LEN: f32 = 10.0;
    /// 四角标宽度。
    pub const CORNER_W: f32 = 3.0;
    /// 标签内边距。
    pub const LABEL_PAD: f32 = 6.0;
    /// 标签高度。
    pub const LABEL_H: f32 = 22.0;
    /// 标签字号。
    pub const LABEL_SIZE: f32 = 12.0;
}

/// 计算一个检查器目标在给定视口内的全部蒙层图元。
///
/// 纯函数：输入目标盒 + 视口宽高，输出有序图元（后画覆盖先画）。
/// 顺序：环形暗化 → 高亮描边 → 四角标 → 标签底 → 标签文本。
pub fn build_overlay(target: &InspectorTarget, view_w: f32, view_h: f32) -> Vec<OverlayPrim> {
    let mut out = Vec::new();
    let [x, y, w, h] = target.rect;
    if w <= 0.0 || h <= 0.0 || view_w <= 0.0 || view_h <= 0.0 {
        return out;
    }
    // 把目标盒裁到视口内（避免标签/角标跑出窗口）。
    let x0 = x.max(0.0);
    let y0 = y.max(0.0);
    let x1 = (x + w).min(view_w);
    let y1 = (y + h).min(view_h);
    if x1 <= x0 || y1 <= y0 {
        return out;
    }

    // ---- 1. 环形暗化：上/下/左/右四条矩形围住选中区，选中区保持透亮 ----
    // 上：从视口顶到目标顶，横跨全宽
    if y0 > 0.0 {
        out.push(OverlayPrim::Quad {
            rect: [0.0, 0.0, view_w, y0],
            color: style::DIM,
            radius: 0.0,
            border: 0.0,
        });
    }
    // 下：从目标底到视口底
    if y1 < view_h {
        out.push(OverlayPrim::Quad {
            rect: [0.0, y1, view_w, view_h - y1],
            color: style::DIM,
            radius: 0.0,
            border: 0.0,
        });
    }
    // 左：目标左侧、目标纵向范围内
    if x0 > 0.0 {
        out.push(OverlayPrim::Quad {
            rect: [0.0, y0, x0, y1 - y0],
            color: style::DIM,
            radius: 0.0,
            border: 0.0,
        });
    }
    // 右：目标右侧、目标纵向范围内
    if x1 < view_w {
        out.push(OverlayPrim::Quad {
            rect: [x1, y0, view_w - x1, y1 - y0],
            color: style::DIM,
            radius: 0.0,
            border: 0.0,
        });
    }

    // ---- 2. 高亮描边（SDF 描边环，border>0）----
    out.push(OverlayPrim::Quad {
        rect: [x0, y0, x1 - x0, y1 - y0],
        color: style::STROKE,
        radius: 2.0,
        border: style::STROKE_W,
    });

    // ---- 3. 四角标（L 形，两条细矩形拼一个角）----
    let l = style::CORNER_LEN;
    let t = style::CORNER_W;
    // 左上
    out.push(OverlayPrim::Quad { rect: [x0, y0, l, t], color: style::CORNER, radius: 0.0, border: 0.0 });
    out.push(OverlayPrim::Quad { rect: [x0, y0, t, l], color: style::CORNER, radius: 0.0, border: 0.0 });
    // 右上
    out.push(OverlayPrim::Quad { rect: [x1 - l, y0, l, t], color: style::CORNER, radius: 0.0, border: 0.0 });
    out.push(OverlayPrim::Quad { rect: [x1 - t, y0, t, l], color: style::CORNER, radius: 0.0, border: 0.0 });
    // 左下
    out.push(OverlayPrim::Quad { rect: [x0, y1 - t, l, t], color: style::CORNER, radius: 0.0, border: 0.0 });
    out.push(OverlayPrim::Quad { rect: [x0, y1 - l, t, l], color: style::CORNER, radius: 0.0, border: 0.0 });
    // 右下
    out.push(OverlayPrim::Quad { rect: [x1 - l, y1 - t, l, t], color: style::CORNER, radius: 0.0, border: 0.0 });
    out.push(OverlayPrim::Quad { rect: [x1 - t, y1 - l, t, l], color: style::CORNER, radius: 0.0, border: 0.0 });

    // ---- 4. 标签：优先放目标上方，空间不足则放下方 ----
    if !target.label.is_empty() {
        // 估算文本宽度（等宽近似：字号*0.62/字符，CJK 按字号计）。
        let per_char = style::LABEL_SIZE * 0.62;
        let text_w = target.label.chars().map(|c| if c.is_ascii() { per_char } else { style::LABEL_SIZE }).sum::<f32>();
        let bw = text_w + style::LABEL_PAD * 2.0;
        let bh = style::LABEL_H;
        // 水平：贴合目标左边，若超出视口右缘则左移。
        let mut bx = x0;
        if bx + bw > view_w {
            bx = (view_w - bw).max(0.0);
        }
        // 垂直：上方放不下（会被裁）则放到目标内顶部。
        let by = if y0 >= bh + 2.0 {
            y0 - bh - 2.0
        } else if y1 + 2.0 + bh <= view_h {
            y1 + 2.0
        } else {
            y0 + 2.0
        };
        out.push(OverlayPrim::Quad {
            rect: [bx, by, bw, bh],
            color: style::LABEL_BG,
            radius: 4.0,
            border: 0.0,
        });
        out.push(OverlayPrim::Text {
            x: bx + style::LABEL_PAD,
            y: by + (bh - style::LABEL_SIZE) / 2.0,
            text: target.label.clone(),
            size: style::LABEL_SIZE,
            color: style::LABEL_FG,
        });
    }

    out
}

/// 命中测试：给定屏幕点，在目标列表里找最内层（面积最小且包含该点）的节点。
/// inspector 从截图上点选时用；选择"最小包含框"符合"最深元素"直觉。
pub fn hit_target(targets: &[InspectorTarget], px: f32, py: f32) -> Option<usize> {
    let mut best: Option<(u64, usize)> = None;
    for (i, t) in targets.iter().enumerate() {
        let [x, y, w, h] = t.rect;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        if px >= x && px <= x + w && py >= y && py <= y + h {
            let area = (w * h) as u64;
            if best.map(|(a, _)| area < a).unwrap_or(true) {
                best = Some((area, i));
            }
        }
    }
    best.map(|(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(x: f32, y: f32, w: f32, h: f32, label: &str) -> InspectorTarget {
        InspectorTarget {
            node_id: "n1".into(),
            rect: [x, y, w, h],
            label: label.into(),
            show_clip: false,
        }
    }

    #[test]
    fn dim_is_four_ring_quads_around_selection() {
        let prims = build_overlay(&target(100.0, 100.0, 200.0, 100.0, ""), 800.0, 600.0);
        // 4 块暗化 + 1 描边 + 8 角标 = 13
        assert_eq!(prims.len(), 13);
        // 前四块是环形暗化：上(0,0,800,100) 下(0,200,800,400) 左(0,100,100,100) 右(300,100,500,100)
        let quads: Vec<[f32; 4]> = prims.iter().filter_map(|p| match p {
            OverlayPrim::Quad { rect, color, .. } if *color == style::DIM => Some(*rect),
            _ => None,
        }).collect();
        assert_eq!(quads, vec![
            [0.0, 0.0, 800.0, 100.0],
            [0.0, 200.0, 800.0, 400.0],
            [0.0, 100.0, 100.0, 100.0],
            [300.0, 100.0, 500.0, 100.0],
        ]);
    }

    #[test]
    fn selection_region_is_not_dimmed() {
        let prims = build_overlay(&target(100.0, 100.0, 200.0, 100.0, ""), 800.0, 600.0);
        // 没有任何暗化矩形覆盖选中区中心 (200,150)
        for p in &prims {
            if let OverlayPrim::Quad { rect, color, .. } = p {
                if *color == style::DIM {
                    let [x, y, w, h] = *rect;
                    assert!(!(200.0 >= x && 200.0 <= x + w && 150.0 >= y && 150.0 <= y + h),
                        "暗化块 {rect:?} 不应覆盖选中区中心");
                }
            }
        }
    }

    #[test]
    fn stroke_and_corners_present() {
        let prims = build_overlay(&target(10.0, 10.0, 50.0, 40.0, ""), 100.0, 100.0);
        let strokes = prims.iter().filter(|p| matches!(p, OverlayPrim::Quad { border, .. } if *border > 0.0)).count();
        assert_eq!(strokes, 1);
        let corners = prims.iter().filter(|p| matches!(p, OverlayPrim::Quad { color, .. } if *color == style::CORNER)).count();
        assert_eq!(corners, 8);
    }

    #[test]
    fn clamped_to_viewport() {
        // 目标超出视口，暗化块不应出现负值/越界，描边被裁到视口内。
        let prims = build_overlay(&target(-20.0, -10.0, 100.0, 80.0, ""), 60.0, 50.0);
        for p in &prims {
            if let OverlayPrim::Quad { rect, .. } = p {
                assert!(rect[0] >= 0.0 && rect[1] >= 0.0, "负坐标: {rect:?}");
                assert!((rect[0] + rect[2]) <= 60.0 + 0.001, "越界: {rect:?}");
                assert!((rect[1] + rect[3]) <= 50.0 + 0.001, "越界: {rect:?}");
            }
        }
    }

    #[test]
    fn label_above_or_below_and_text() {
        let prims = build_overlay(&target(100.0, 100.0, 200.0, 100.0, "div#buyBtn 160×48"), 800.0, 600.0);
        let texts: Vec<&OverlayPrim> = prims.iter().filter(|p| matches!(p, OverlayPrim::Text { .. })).collect();
        assert_eq!(texts.len(), 1);
        if let OverlayPrim::Text { text, x, y, .. } = texts[0] {
            assert_eq!(text, "div#buyBtn 160×48");
            assert!(*x >= 100.0 && *y < 100.0, "标签应在目标上方: x={x} y={y}");
        }
        // 标签底色在文本之前（先画底再画字）
        let bg_pos = prims.iter().position(|p| matches!(p, OverlayPrim::Quad { color, .. } if *color == style::LABEL_BG)).unwrap();
        let tx_pos = prims.iter().position(|p| matches!(p, OverlayPrim::Text { .. })).unwrap();
        assert!(bg_pos < tx_pos);
    }

    #[test]
    fn empty_target_yields_nothing() {
        assert!(build_overlay(&target(0.0, 0.0, 0.0, 0.0, "x"), 800.0, 600.0).is_empty());
        assert!(build_overlay(&target(0.0, 0.0, 10.0, 10.0, "x"), 0.0, 0.0).is_empty());
    }

    #[test]
    fn hit_picks_deepest_smallest_box() {
        let targets = vec![
            target(0.0, 0.0, 800.0, 600.0, "root"),
            target(100.0, 100.0, 200.0, 200.0, "panel"),
            target(150.0, 150.0, 50.0, 50.0, "btn"),
        ];
        assert_eq!(hit_target(&targets, 175.0, 175.0), Some(2)); // 最内层 btn
        assert_eq!(hit_target(&targets, 50.0, 50.0), Some(0));   // 只有 root
        assert_eq!(hit_target(&targets, 900.0, 900.0), None);    // 视口外
    }
}
