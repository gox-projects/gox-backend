package rustbackend

import (
	"testing"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

func TestToEditorCommand_Text(t *testing.T) {
	// ime_commit 整串 → EditorCmdText
	cmd, ok := ToEditorCommand(InputEvent{Kind: "ime_commit", Text: "你好"})
	if !ok || cmd.Kind != widgets.EditorCmdText || cmd.TextCommand.Kind != "ime_commit" {
		t.Fatalf("ime_commit 转换错误: %+v ok=%v", cmd, ok)
	}
	// key_command paste → EditorCmdText，载荷透传
	cmd, ok = ToEditorCommand(InputEvent{Kind: "key_command", Event: "paste", ClipboardData: "abc"})
	if !ok || cmd.TextCommand.Command != "paste" || cmd.TextCommand.ClipboardData != "abc" {
		t.Fatalf("paste 转换错误: %+v ok=%v", cmd, ok)
	}
}

// TestDeleteForwardEndToEnd 验证 DeleteForward 断链修复的下半段：
// Rust 发出的 delete kind → ToEditorCommand → ConnectedEditor.OnEvent → 文本真删一字。
// （上半段 lib.rs 用 to_wire(...,"delete") 已由 cargo check 覆盖。）
func TestDeleteForwardEndToEnd(t *testing.T) {
	st := widgets.NewEditorState("abc")
	st.SetCursor(0, 0) // 光标在行首，Delete 应删掉 'a'
	ed := widgets.NewConnectedEditorWithState(st, nil, widgets.TextCommandEnv{})
	cmd, ok := ToEditorCommand(InputEvent{Kind: "delete"})
	if !ok || cmd.Kind != widgets.EditorCmdText || cmd.TextCommand.Kind != "delete" {
		t.Fatalf("delete 应转成 EditorCmdText/CmdDelete，实际 %+v ok=%v", cmd, ok)
	}
	ed.OnEvent(cmd)
	if got := st.Text(); got != "bc" {
		t.Fatalf("DeleteForward 应删掉首字符，期望 \"bc\" 实际 %q", got)
	}
}

func TestToEditorCommand_Pointer(t *testing.T) {
	cmd, ok := ToEditorCommand(InputEvent{Kind: "pointer_down", X: 130, Y: 45, Detail: 2})
	if !ok || cmd.Kind != widgets.EditorCmdPointer || cmd.X != 130 || cmd.Y != 45 || cmd.Detail != 2 {
		t.Fatalf("pointer_down 转换错误: %+v ok=%v", cmd, ok)
	}
	// Detail=0 归一为 1
	cmd, _ = ToEditorCommand(InputEvent{Kind: "pointer_down"})
	if cmd.Detail != 1 {
		t.Fatalf("Detail=0 应归一为 1，实际 %d", cmd.Detail)
	}
	// pointer_down 带 shift 应透传（供 core 做 Shift+点击扩展选区）
	cmd, ok = ToEditorCommand(InputEvent{Kind: "pointer_down", X: 10, Y: 20, Mods: "shift"})
	if !ok || !cmd.Shift {
		t.Fatalf("pointer_down 的 shift 应透传，实际 %+v", cmd)
	}
	// 字级命中 CharIndex 应透传（渲染层 cluster 表算出的 rune 列）
	cmd, ok = ToEditorCommand(InputEvent{Kind: "pointer_down", CharIndex: 5})
	if !ok || cmd.CharIndex != 5 {
		t.Fatalf("pointer_down 的 CharIndex 应透传，实际 %+v", cmd)
	}
}

func TestToEditorCommand_PointerDrag(t *testing.T) {
	// pointer_move → EditorCmdPointerSel（拖拽扩展，坐标透传）
	cmd, ok := ToEditorCommand(InputEvent{Kind: "pointer_move", X: 130, Y: 46, CharIndex: 7})
	if !ok || cmd.Kind != widgets.EditorCmdPointerSel || cmd.X != 130 || cmd.Y != 46 || cmd.CharIndex != 7 {
		t.Fatalf("pointer_move 应转成 EditorCmdPointerSel 并透传 CharIndex，实际 %+v ok=%v", cmd, ok)
	}
	// pointer_up → EditorCmdPointerUp（复位 core 拖拽状态机）
	cmd, ok = ToEditorCommand(InputEvent{Kind: "pointer_up"})
	if !ok || cmd.Kind != widgets.EditorCmdPointerUp {
		t.Fatalf("pointer_up 应转成 EditorCmdPointerUp，实际 %+v ok=%v", cmd, ok)
	}
}

func TestToEditorCommand_Nav(t *testing.T) {
	cases := []struct {
		ev   InputEvent
		kind string
	}{
		{InputEvent{Kind: "key", Text: "ArrowLeft", Mods: "ctrl+shift"}, widgets.EditorCmdMoveWord},
		{InputEvent{Kind: "key", Text: "ArrowDown", Mods: "shift"}, widgets.EditorCmdMove},
		{InputEvent{Kind: "key", Text: "Home"}, widgets.EditorCmdHome},
		{InputEvent{Kind: "key", Text: "End"}, widgets.EditorCmdEnd},
		{InputEvent{Kind: "key", Text: "Enter", Mods: "ctrl"}, widgets.EditorCmdRun},
		{InputEvent{Kind: "key", Text: "Enter"}, widgets.EditorCmdNewline},
		{InputEvent{Kind: "key", Text: "Tab"}, widgets.EditorCmdTab},
	}
	for _, c := range cases {
		cmd, ok := ToEditorCommand(c.ev)
		if !ok || cmd.Kind != c.kind {
			t.Errorf("%+v 期望 kind=%s，实际 %+v ok=%v", c.ev, c.kind, cmd, ok)
		}
	}
	// 普通可打印字符 key（非文本命令）不应被导航转换吞掉
	if _, ok := ToEditorCommand(InputEvent{Kind: "key", Text: "a"}); ok {
		t.Fatal("普通字符 key 不应转成编辑器命令（应走 ime_commit）")
	}
}

func TestEditorLineBoxes_Nil(t *testing.T) {
	p := EditorLineBoxes(nil)
	if p == nil || len(p()) != 0 {
		t.Fatal("nil window 应返回空的 LineBoxProvider")
	}
}

// TestToEditorCommand_HitOwner 验证字级命中归属字段透传到 EditorCommand：
// core 用它做 NodeID+CharIndex 绑定校验，任何一层漏拷都会让校验失效。
func TestToEditorCommand_HitOwner(t *testing.T) {
	cmd, ok := ToEditorCommand(InputEvent{
		Kind: "pointer_down", X: 10, Y: 20, CharIndex: 3,
		HitNodeID: "42", HitOwnerID: "11", HitProbe: true,
	})
	if !ok {
		t.Fatal("pointer_down 应转成 EditorCommand")
	}
	if cmd.HitNodeID != "42" || cmd.HitOwnerID != "11" || !cmd.HitProbed {
		t.Fatalf("命中归属字段未透传: node=%q owner=%q probe=%v", cmd.HitNodeID, cmd.HitOwnerID, cmd.HitProbed)
	}
	// pointer_move 同样透传（拖拽时归属校验也生效）
	cmd, ok = ToEditorCommand(InputEvent{
		Kind: "pointer_move", CharIndex: 5, HitOwnerID: "9", HitProbe: true,
	})
	if !ok || cmd.HitOwnerID != "9" || !cmd.HitProbed {
		t.Fatalf("pointer_move 归属字段未透传: %+v ok=%v", cmd, ok)
	}
}

// TestNodeIDFromBox 验证 debug box 的 nid（JSON 数字→float64 / 字符串）归一成十进制串，
// 避免 "17.0" 这种串导致与 wire 的 "17" 比对失败。
func TestNodeIDFromBox(t *testing.T) {
	cases := []struct {
		in   any
		want string
	}{
		{float64(17), "17"},
		{float64(0), ""},
		{int(9), "9"},
		{"42", "42"},
		{nil, ""},
	}
	for _, c := range cases {
		if got := nodeIDFromBox(c.in); got != c.want {
			t.Errorf("nodeIDFromBox(%v)=%q，期望 %q", c.in, got, c.want)
		}
	}
}
