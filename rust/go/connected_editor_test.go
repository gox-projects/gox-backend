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
