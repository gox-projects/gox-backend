package rustbackend

import (
	"testing"
	"time"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

// TestHitTranslator_ClickCount 验证 400ms 同点位连击累加：1→2→3，
// 超时/移开/Shift 各自重置为 1。与 Editor 既有 updateClickCount 语义一致。
func TestHitTranslator_ClickCount(t *testing.T) {
	tr := NewHitTranslator()
	mk := func(x, y float64, mods string) InputEvent {
		return InputEvent{Kind: "pointer_down", X: float32(x), Y: float32(y), Mods: mods}
	}

	if got := tr.track(mk(100, 200, "")); got != 1 {
		t.Fatalf("首次点击应为 1，实际 %d", got)
	}
	if got := tr.track(mk(101, 201, "")); got != 2 {
		t.Fatalf("同点位第二击应为 2，实际 %d", got)
	}
	if got := tr.track(mk(100, 199, "")); got != 3 {
		t.Fatalf("同点位第三击应为 3，实际 %d", got)
	}
	// 移动超过 6px → 重置。
	if got := tr.track(mk(120, 200, "")); got != 1 {
		t.Fatalf("位移应重置为 1，实际 %d", got)
	}
	// Shift 点击不参与连击。
	if got := tr.track(mk(120, 200, "shift")); got != 1 {
		t.Fatalf("Shift 点击应为 1，实际 %d", got)
	}
	// 超时 → 重置。
	tr.clickTime = time.Now().Add(-time.Second)
	if got := tr.track(mk(120, 200, "")); got != 1 {
		t.Fatalf("超时应重置为 1，实际 %d", got)
	}
}

// TestHitTranslator_ToInputHitDetail 验证 translator 把连击计数写进 InputHitCommand.Detail，
// 且只在 pointer_down 累加；pointer_move 不受影响（拖拽保持原语义）。
func TestHitTranslator_ToInputHitDetail(t *testing.T) {
	tr := NewHitTranslator()
	base := InputEvent{Kind: "pointer_down", X: 50, Y: 60, HitNodeID: "12", CharIndex: 3}

	cmd1, ok := tr.ToInputHit(base)
	if !ok || cmd1.Kind != widgets.InputHitDown || cmd1.Detail != 1 {
		t.Fatalf("第一击 Detail 应为 1，got cmd=%+v ok=%v", cmd1, ok)
	}
	base.X, base.Y = 51, 61
	cmd2, ok := tr.ToInputHit(base)
	if !ok || cmd2.Detail != 2 {
		t.Fatalf("第二击 Detail 应为 2，got cmd=%+v ok=%v", cmd2, ok)
	}
	base.X, base.Y = 52, 62
	cmd3, ok := tr.ToInputHit(base)
	if !ok || cmd3.Detail != 3 {
		t.Fatalf("第三击 Detail 应为 3，got cmd=%+v ok=%v", cmd3, ok)
	}

	// pointer_move 不累加连击：Detail 保持纯函数透传值（wire 0→clamp 1）。
	move := InputEvent{Kind: "pointer_move", X: 52, Y: 62, CharIndex: 4, Detail: 0}
	mcmd, ok := tr.ToInputHit(move)
	if !ok || mcmd.Kind != widgets.InputHitMove || mcmd.Detail != 1 {
		t.Fatalf("move 不应累加连击，Detail 应为 1，got cmd=%+v ok=%v", mcmd, ok)
	}
}

// TestHitTranslator_ToEditorCommandDetail 验证 Editor 与 Input 共用 translator 后，
// pointer_down 的 EditorCommand.Detail 同样得到真实连击计数（替代 playground 手写逻辑）。
func TestHitTranslator_ToEditorCommandDetail(t *testing.T) {
	tr := NewHitTranslator()
	down := InputEvent{Kind: "pointer_down", X: 10, Y: 20, CharIndex: 2}

	cmd1, ok := tr.ToEditorCommand(down)
	if !ok || cmd1.Kind != widgets.EditorCmdPointer || cmd1.Detail != 1 {
		t.Fatalf("Editor 第一击 Detail 应为 1，got cmd=%+v ok=%v", cmd1, ok)
	}
	down.X, down.Y = 11, 21
	cmd2, ok := tr.ToEditorCommand(down)
	if !ok || cmd2.Detail != 2 {
		t.Fatalf("Editor 第二击 Detail 应为 2，got cmd=%+v ok=%v", cmd2, ok)
	}
}
