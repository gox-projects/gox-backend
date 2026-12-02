package androidbackend

// TouchGate 是平台无关的手势判定状态机：把原始 down/move/up 序列判定为
// tap（点击）或 drag（拖动/滚动）。从 Window.OnTouch 抽出，独立可测。
//
// 判定契约（两代 bug 的根因都在这里，务必按此理解）：
//  - 「是否点击」只看从 ACTION_DOWN 到 ACTION_UP 的**总位移**：
//    总位移小 = 手指基本原地起落 = 点击；总位移大 = 明确滑动 = 滚动。
//    绝不能用「最后一小段位移」——滚动抬手前最后一帧很小，旧实现据此误判
//    成 tap → 编辑器双击/光标误触（上一轮 bug）。
//  - 也绝不能用「中途是否超过过单帧阈值」这个布尔量来否决点击：
//    真机点击按钮时手指几乎必然有 >8px 的抖动再回到原位，若一旦超阈值就
//    永久否决 tap，按钮就完全点不动（本轮回归）。总位移才是意图的可靠信号。
//  - drag 的 dy 用「增量」：每帧相对上一帧推进起点，滚动平滑且不会累积跳变。
type TouchGate struct {
	active   bool
	downY    float32 // ACTION_DOWN 的原始 y，永不推进——tap 判定的唯一基准
	startY   float32 // 增量滚动起点，每帧 drag 后推进到当前点
	moved    bool    // 总位移是否超过 TapMoveLimit（一旦确定不再翻回）
}

// DragThreshold 是触发增量滚动的单帧位移阈值（逻辑像素）。
// 换算到物理像素需乘 dpr；dpr=2.25 时约 18 物理 px，符合手指滑动的最小意图。
const DragThreshold float32 = 8

// TapMoveLimit 是从 DOWN 到 UP 的总位移上限：超过即判定为滚动，不再当 tap。
// 比单帧 DragThreshold 大，宽容点击时手指的自然抖动。
const TapMoveLimit float32 = 20

// Reset 开始新手势（ACTION_DOWN）。
func (g *TouchGate) Reset(y float32) {
	g.active = true
	g.downY = y
	g.startY = y
	g.moved = false
}

// Move 处理 ACTION_MOVE。返回 (是否触发增量滚动, dy)。
// dy 是相对上一起点的增量（调用方据此滚动）；起点推进到当前点。
// 同时用「相对 DOWN 的总位移」更新 moved，供 End 判定 tap。
func (g *TouchGate) Move(y float32) (bool, float32) {
	if !g.active {
		return false, 0
	}
	total := y - g.downY
	if total < -TapMoveLimit || total > TapMoveLimit {
		g.moved = true
	}
	dy := y - g.startY
	if dy < -DragThreshold || dy > DragThreshold {
		g.startY = y // 增量滚动：起点推进到当前点
		return true, dy
	}
	return false, dy
}

// End 处理 ACTION_UP/CANCEL。返回是否应判定为 tap。
// 唯一依据：整个手势总位移是否超过 TapMoveLimit（Move 期间一旦超过就置 moved）。
// 中途超过单帧阈值的抖动只要最终回到原位（总位移小），仍是 tap。
func (g *TouchGate) End(y float32) bool {
	if !g.active {
		return false
	}
	g.active = false
	total := y - g.downY
	if total < -TapMoveLimit || total > TapMoveLimit {
		g.moved = true
	}
	return !g.moved
}

// IsDragging 返回当前手势总位移是否已判定为滚动。
func (g *TouchGate) IsDragging() bool { return g.active && g.moved }
