package androidbackend

import "testing"

// 场景：向下滚动手势（DOWN → 多帧 MOVE → UP）。
// 关键点：MOVE 每帧推进起点，抬手时最后一小段 dy 很小，
// 旧实现据此误判为 tap → 编辑器双击误触。TouchGate 应用 dragged 标志杜绝。
func TestTouchGateScrollDoesNotBecomeTap(t *testing.T) {
	var g TouchGate
	g.Reset(100)
	drags := 0
	// 连续向下滚动，每帧 12px（超过 8px 阈值 → drag）
	for y := float32(112); y <= 200; y += 12 {
		if dragging, _ := g.Move(y); dragging {
			drags++
		}
	}
	// 抬手：最后一小段 dy 很小（4px < 20），旧实现会误触发 tap
	if g.End(204) {
		t.Fatal("滚动抬手不应判定为 tap（编辑器双击误触根因）")
	}
	if drags == 0 {
		t.Fatal("滚动应触发 drag")
	}
}

// 场景：轻点（DOWN → UP 无位移）应正常 tap，不能被滚动修复误伤。
func TestTouchGateTapStillWorks(t *testing.T) {
	var g TouchGate
	g.Reset(50)
	if g.End(51) != true {
		t.Fatal("轻点应判定为 tap")
	}
}

// 场景：小位移（< 拖动阈值）抬手仍算 tap，保持点击灵敏度。
func TestTouchGateSmallMoveStillTaps(t *testing.T) {
	var g TouchGate
	g.Reset(50)
	if d, _ := g.Move(56); d { // 6px < 8，不触发 drag
		t.Fatal("6px 位移不应触发 drag")
	}
	if g.End(60) != true { // 总位移 10 < 20
		t.Fatal("未达拖动阈值的小位移应判定为 tap")
	}
}

// 场景：单次大位移（未经过 Move，直接 UP 位移 30px）也不算 tap。
func TestTouchGateBigJumpNotTap(t *testing.T) {
	var g TouchGate
	g.Reset(50)
	if g.End(80) {
		t.Fatal("30px 位移不应判定为 tap")
	}
}

// 场景：拖动后的新手势应重置 dragged，轻点仍能 tap。
func TestTouchGateResetAfterDrag(t *testing.T) {
	var g TouchGate
	g.Reset(100)
	g.Move(120)        // 触发 drag
	g.End(120)         // 不 tap
	g.Reset(200)       // 新手势
	if !g.End(201) {
		t.Fatal("拖动后的新手势轻点应能 tap（dragged 必须被 Reset 清除）")
	}
}

// 场景：向上滚动（dy 为负）同样不误触 tap。
func TestTouchGateScrollUp(t *testing.T) {
	var g TouchGate
	g.Reset(200)
	drags := 0
	for y := float32(188); y >= 100; y -= 12 {
		if dragging, _ := g.Move(y); dragging {
			drags++
		}
	}
	if g.End(96) {
		t.Fatal("向上滚动抬手不应判定为 tap")
	}
	if drags == 0 {
		t.Fatal("向上滚动应触发 drag")
	}
}

// 场景（本轮真机回归）：点击按钮时手指抖动超过单帧阈值再回到原位。
// 人眼是一次点击；必须判定为 tap，否则所有按钮点不动。
func TestTouchGateClickWithJitterStillTaps(t *testing.T) {
	var g TouchGate
	g.Reset(100)
	g.Move(112) // 抖动 +12px（超过 DragThreshold=8）触发增量滚动
	g.Move(105) // 手指往回
	if !g.End(101) { // 抬手总位移 1px = 点击
		t.Fatal("带抖动的点击应判定为 tap（真机按钮点不动的根因）")
	}
}

// 场景：点击时抖动到接近上限但没超过，仍算 tap。
func TestTouchGateClickJitterWithinLimitTaps(t *testing.T) {
	var g TouchGate
	g.Reset(100)
	g.Move(115) // 中途抖动 15px < TapMoveLimit
	if !g.End(100) {
		t.Fatal("抖动后回到原位的点击应判定为 tap")
	}
}

// 场景：抖动过程中确实滑出 TapMoveLimit 再回来，仍不算 tap（是滚动意图）。
func TestTouchGateBigJitterBackIsScroll(t *testing.T) {
	var g TouchGate
	g.Reset(100)
	g.Move(130) // 总位移 30 > 20 → moved=true，即使回到原位也不 tap
	if g.End(100) {
		t.Fatal("总位移曾超过上限的手势不应判定为 tap")
	}
}
