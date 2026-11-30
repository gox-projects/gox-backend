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
