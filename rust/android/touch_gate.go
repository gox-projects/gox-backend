package androidbackend

// TouchGate 是平台无关的手势判定状态机：把原始 down/move/up 序列判定为
// tap（点击）或 drag（拖动/滚动）。从 Window.OnTouch 抽出，独立可测。
//
// 核心契约（用户手势不误触的根因）：
//  - 本次手势一旦进入 drag（MOVE 位移超过阈值），后续抬手绝不再当 tap；
//  - 不能只看"最后一小段位移"——滚动时 touchStart 每帧被重置，抬手前的
//    最后一小段往往很小，旧实现据此误判为点击 → 编辑器双击/光标误触。
type TouchGate struct {
	active   bool
	dragged  bool
	startY   float32
	draggedD float32 // 最近一次 drag 的 dy（向上/向下），供上层滚动方向使用
}

// DragThreshold 是逻辑像素的拖动判定阈值（超过即进入滚动）。
// 换算到物理像素需乘 dpr；dpr=2.25 时约 18 物理 px，符合手指滑动的最小意图。
const DragThreshold float32 = 8

// TapMoveLimit 是未触发 drag 时允许的累计位移上限（超过也不当 tap）。
const TapMoveLimit float32 = 20

// Reset 开始新手势（ACTION_DOWN）。
func (g *TouchGate) Reset(y float32) {
	g.active = true
	g.dragged = false
	g.startY = y
	g.draggedD = 0
}

// Move 处理 ACTION_MOVE。返回 (是否触发 drag, dy)。
// dy 是相对上一起点的增量（调用方应据此滚动并更新起点）。
func (g *TouchGate) Move(y float32) (bool, float32) {
	if !g.active {
		return false, 0
	}
	dy := y - g.startY
	if dy < -DragThreshold || dy > DragThreshold {
		g.dragged = true
		g.draggedD = dy
		g.startY = y // 增量滚动：起点推进到当前点
		return true, dy
	}
	return false, dy
}

// End 处理 ACTION_UP/CANCEL。返回是否应判定为 tap。
// 只要中途拖动过（dragged），一律不是 tap——这是滚动不误触编辑器的关键。
func (g *TouchGate) End(y float32) bool {
	if !g.active {
		return false
	}
	g.active = false
	if g.dragged {
		g.dragged = false
		return false
	}
	dy := y - g.startY
	return !(dy < -TapMoveLimit || dy > TapMoveLimit)
}

// IsDragging 返回当前手势是否已进入拖动状态。
func (g *TouchGate) IsDragging() bool { return g.active && g.dragged }
