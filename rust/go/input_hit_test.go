package rustbackend

import (
	"testing"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

// TestToInputHit_WireFields 验证 pointer 事件到 InputHitCommand 的转换：
// hit_node_id / char_index / detail / shift 原样透传，非 pointer 事件不消费。
func TestToInputHit_WireFields(t *testing.T) {
	cases := []struct {
		kind       string
		wantKind   string
		wantOK     bool
		charIndex  int
		hitNodeID  string
		mods       string
		detail     int
		wantShift  bool
		wantDetail int
	}{
		{"pointer_down", widgets.InputHitDown, true, 5, "42", "shift", 2, true, 2},
		{"pointer_move", widgets.InputHitMove, true, 7, "99", "", 0, false, 1},
		{"pointer_up", widgets.InputHitUp, true, -1, "", "", 0, false, 1},
		{"pointer_down", widgets.InputHitDown, true, 0, "7", "", 0, false, 1},
	}
	for _, tc := range cases {
		cmd, ok := ToInputHit(InputEvent{
			Kind: tc.kind, CharIndex: tc.charIndex, HitNodeID: tc.hitNodeID,
			Mods: tc.mods, Detail: tc.detail,
		})
		if ok != tc.wantOK {
			t.Fatalf("%s: ok=%v 期望 %v", tc.kind, ok, tc.wantOK)
		}
		if cmd.Kind != tc.wantKind {
			t.Fatalf("%s: Kind=%q 期望 %q", tc.kind, cmd.Kind, tc.wantKind)
		}
		if tc.kind == "pointer_up" {
			continue
		}
		if cmd.CharIndex != tc.charIndex {
			t.Fatalf("%s: CharIndex=%d 期望 %d", tc.kind, cmd.CharIndex, tc.charIndex)
		}
		if cmd.HitNodeID != tc.hitNodeID {
			t.Fatalf("%s: HitNodeID=%q 期望 %q", tc.kind, cmd.HitNodeID, tc.hitNodeID)
		}
		if cmd.Shift != tc.wantShift {
			t.Fatalf("%s: Shift=%v 期望 %v", tc.kind, cmd.Shift, tc.wantShift)
		}
		if cmd.Detail != tc.wantDetail {
			t.Fatalf("%s: Detail=%d 期望 %d", tc.kind, cmd.Detail, tc.wantDetail)
		}
	}
}

// TestToInputHit_NonPointerRejected 验证非 pointer 事件（文本命令/滚轮/按键）不转成命中命令。
func TestToInputHit_NonPointerRejected(t *testing.T) {
	for _, kind := range []string{"ime_commit", "ime_preedit", "backspace", "key_command", "wheel", "click", "focus"} {
		if _, ok := ToInputHit(InputEvent{Kind: kind}); ok {
			t.Fatalf("%q 不应转成 InputHitCommand", kind)
		}
	}
}
