//! 原生拖拽手势状态机（L4 输入转换层）。
//!
//! 职责：把连续的「左键按下 / 指针移动 / 左键松开」物理手势，翻译成 HTML5
//! drag-and-drop 语义的事件序列（dragstart → dragover* → drop + dragend）。
//! 纯逻辑、不依赖 winit / wgpu，便于单元测试；事件回投由调用方（lib.rs）完成。
//!
//! dataTransfer：源在 dragstart 后经 `set_payload` 写入载荷（Go 侧通过 C ABI
//! 回写），随后 dragover / drop 事件携带该载荷回投，形成浏览器式的双向会话。

/// 拖拽手势所处阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragPhase {
    /// 空闲：没有按下，或手势已结束。
    Idle,
    /// 已按下但未越过阈值：仍是潜在点击，尚未进入拖拽。
    Armed,
    /// 已越过阈值：正在拖拽。
    Dragging,
}

/// 状态机产出的一个 drag 事件（尚未序列化为 wire）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragSignal {
    /// 拖拽开始：node = 拖拽源（按下命中的节点）。
    Start { node: String },
    /// 拖拽经过：node = 当前指针命中的节点（可能随移动变化）。
    Over { node: String },
    /// 放置：node = 当前指针命中的节点。
    Drop { node: String },
    /// 拖拽结束：node = 拖拽源。
    End { node: String },
}

/// 拖拽手势状态机。
///
/// 用法：
/// - `pointer_down` 记录起点与源节点（phase → Armed）
/// - `pointer_move` 在 Armed 且位移超过阈值时发 Start（phase → Dragging），
///   Dragging 期间每次移动发 Over
/// - `pointer_up` 在 Dragging 时发 Drop + End（phase → Idle）；Armed 时仅清理
#[derive(Debug, Clone)]
pub struct DragMachine {
    phase: DragPhase,
    start_x: f32,
    start_y: f32,
    src_node: String,
    payload: String,
    threshold: f32,
}

impl DragMachine {
    /// 以给定位移阈值（逻辑像素）创建状态机。推荐 4.0：足以过滤手抖，又不至于难触发。
    pub fn new(threshold: f32) -> Self {
        Self {
            phase: DragPhase::Idle,
            start_x: 0.0,
            start_y: 0.0,
            src_node: String::new(),
            payload: String::new(),
            threshold: threshold.max(0.5),
        }
    }

    pub fn phase(&self) -> DragPhase {
        self.phase
    }

    pub fn is_dragging(&self) -> bool {
        self.phase == DragPhase::Dragging
    }

    /// 源在 dragstart 之后写入的 dataTransfer 载荷。
    pub fn set_payload(&mut self, s: &str) {
        self.payload = s.to_string();
    }

    pub fn payload(&self) -> &str {
        &self.payload
    }

    fn clear(&mut self) {
        self.phase = DragPhase::Idle;
        self.src_node.clear();
        self.payload.clear();
    }

    /// 左键按下：记录起点与命中节点，进入 Armed。
    pub fn pointer_down(&mut self, x: f32, y: f32, node: &str) {
        self.phase = DragPhase::Armed;
        self.start_x = x;
        self.start_y = y;
        self.src_node = node.to_string();
        self.payload.clear();
    }

    /// 指针移动。返回本次应回投的 drag 事件（可能为空）。
    pub fn pointer_move(&mut self, x: f32, y: f32, node: &str) -> Vec<DragSignal> {
        match self.phase {
            DragPhase::Armed => {
                let dx = x - self.start_x;
                let dy = y - self.start_y;
                if (dx * dx + dy * dy).sqrt() >= self.threshold {
                    self.phase = DragPhase::Dragging;
                    let src = self.src_node.clone();
                    // 越阈值的这一帧同时产生 Start 与首个 Over，让目标立即获得高亮反馈。
                    vec![
                        DragSignal::Start { node: src },
                        DragSignal::Over { node: node.to_string() },
                    ]
                } else {
                    Vec::new()
                }
            }
            DragPhase::Dragging => vec![DragSignal::Over { node: node.to_string() }],
            DragPhase::Idle => Vec::new(),
        }
    }

    /// 左键松开。返回本次应回投的 drag 事件（可能为空）。
    /// 注意：不清 payload —— drop 事件需要携带它；调用方在事件全部回投后再 `clear`。
    pub fn pointer_up(&mut self, _x: f32, _y: f32, node: &str) -> Vec<DragSignal> {
        match self.phase {
            DragPhase::Dragging => {
                let src = self.src_node.clone();
                self.phase = DragPhase::Idle;
                vec![
                    DragSignal::Drop { node: node.to_string() },
                    DragSignal::End { node: src },
                ]
            }
            _ => {
                self.clear();
                Vec::new()
            }
        }
    }

    /// 取消手势（如窗口失焦）：拖拽中补发 End，避免目标卡在 dragging 视觉态。
    pub fn cancel(&mut self) -> Vec<DragSignal> {
        match self.phase {
            DragPhase::Dragging => {
                let src = self.src_node.clone();
                self.clear();
                vec![DragSignal::End { node: src }]
            }
            _ => {
                self.clear();
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn armed_under_threshold_emits_nothing() {
        let mut m = DragMachine::new(4.0);
        m.pointer_down(10.0, 10.0, "card-1");
        assert_eq!(m.phase(), DragPhase::Armed);
        assert!(m.pointer_move(12.0, 11.0, "card-1").is_empty());
        assert_eq!(m.phase(), DragPhase::Armed);
    }

    #[test]
    fn crossing_threshold_starts_drag_with_over() {
        let mut m = DragMachine::new(4.0);
        m.pointer_down(10.0, 10.0, "card-1");
        let evs = m.pointer_move(20.0, 10.0, "col-2");
        assert_eq!(
            evs,
            vec![
                DragSignal::Start { node: "card-1".into() },
                DragSignal::Over { node: "col-2".into() },
            ]
        );
        assert_eq!(m.phase(), DragPhase::Dragging);
    }

    #[test]
    fn dragging_emits_over_each_move() {
        let mut m = DragMachine::new(4.0);
        m.pointer_down(0.0, 0.0, "card-1");
        let _ = m.pointer_move(10.0, 0.0, "col-2");
        assert_eq!(
            m.pointer_move(30.0, 5.0, "card-3"),
            vec![DragSignal::Over { node: "card-3".into() }]
        );
    }

    #[test]
    fn drop_emits_drop_then_end_and_clears() {
        let mut m = DragMachine::new(4.0);
        m.pointer_down(0.0, 0.0, "card-1");
        let _ = m.pointer_move(10.0, 0.0, "col-2");
        m.set_payload(r#"{"col":"c-todo","card":"k1"}"#);
        let evs = m.pointer_up(10.0, 0.0, "col-2");
        assert_eq!(
            evs,
            vec![
                DragSignal::Drop { node: "col-2".into() },
                DragSignal::End { node: "card-1".into() },
            ]
        );
        // drop 之后载荷仍在，供调用方序列化到 drop 事件。
        assert_eq!(m.payload(), r#"{"col":"c-todo","card":"k1"}"#);
        assert_eq!(m.phase(), DragPhase::Idle);
    }

    #[test]
    fn armed_release_is_plain_click() {
        let mut m = DragMachine::new(4.0);
        m.pointer_down(10.0, 10.0, "card-1");
        assert!(m.pointer_up(11.0, 10.0, "card-1").is_empty());
        assert_eq!(m.phase(), DragPhase::Idle);
    }

    #[test]
    fn cancel_dragging_emits_end() {
        let mut m = DragMachine::new(4.0);
        m.pointer_down(0.0, 0.0, "card-1");
        let _ = m.pointer_move(10.0, 0.0, "col-2");
        assert_eq!(
            m.cancel(),
            vec![DragSignal::End { node: "card-1".into() }]
        );
        assert_eq!(m.phase(), DragPhase::Idle);
        assert!(m.payload().is_empty());
    }

    #[test]
    fn threshold_is_clamped_to_positive() {
        let m = DragMachine::new(0.0);
        assert!(m.threshold > 0.0);
    }
}
