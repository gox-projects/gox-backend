package androidbackend

import "testing"

// 阶段 7：验证 Android TextInputEvent → 统一 TextCommand 的无损语义适配。
// 关键守卫：commitText 整串提交（根治中文逐字符丢字）、deleteSurrounding 字节数、
// keyCode 归一到与桌面同款规范键名。wire 结构（Kind/Text/Arg1/Arg2）保持不变。

func TestCommitIsWholeString(t *testing.T) {
	// 模拟中文输入法一次 commitText("中文输入法")：必须整串带出，不逐 rune。
	ev := TextInputEvent{Kind: TextCommit, Text: "中文输入法"}
	cmd := ev.ToCommand()
	if cmd.Kind != CmdCommit {
		t.Fatalf("期望 CmdCommit, got %d", cmd.Kind)
	}
	if cmd.Text != "中文输入法" {
		t.Fatalf("期望整串「中文输入法」, got %q", cmd.Text)
	}
	if len([]rune(cmd.Text)) != 5 {
		t.Errorf("整串应含 5 个汉字, got %d", len([]rune(cmd.Text)))
	}
}

func TestDeleteSurroundingBytes(t *testing.T) {
	ev := TextInputEvent{Kind: TextDeleteAround, Arg1: 3, Arg2: 2}
	cmd := ev.ToCommand()
	if cmd.Kind != CmdDeleteSurrounding {
		t.Fatalf("期望 CmdDeleteSurrounding, got %d", cmd.Kind)
	}
	if cmd.Arg1 != 3 || cmd.Arg2 != 2 {
		t.Errorf("期望删除 before=3 after=2, got before=%d after=%d", cmd.Arg1, cmd.Arg2)
	}
}

func TestKeyCodeMapping(t *testing.T) {
	cases := []struct {
		code int
		want TextCommandKind
		name string
	}{
		{keycodeDel, CmdDeleteBackward, "backspace"},
		{keycodeForwardDel, CmdDeleteForward, "delete"},
		{keycodeEnter, CmdKeyCommand, "enter"},
		{keycodeEscape, CmdKeyCommand, "escape"},
		{keycodeDpadLeft, CmdKeyCommand, "left"},
		{keycodeMoveHome, CmdKeyCommand, "home"},
		{9999, CmdKeyCommand, ""}, // 未知键码：命令类型仍是 key_command，但键名为空 → 消费方可忽略
	}
	for _, c := range cases {
		ev := TextInputEvent{Kind: TextKey, Arg1: c.code}
		cmd := ev.ToCommand()
		if cmd.Kind != c.want {
			t.Errorf("keyCode=%d: 期望 kind=%d, got %d", c.code, c.want, cmd.Kind)
		}
		if cmd.Text != c.name {
			t.Errorf("keyCode=%d: 期望键名 %q, got %q", c.code, c.name, cmd.Text)
		}
	}
}

func TestKeyEventExplicitTextWins(t *testing.T) {
	// Kotlin 若已在 Text 给出规范键名，应优先采用，不被 keyCode 归一覆盖。
	ev := TextInputEvent{Kind: TextKey, Text: "select_all", Arg1: 29 /* KEYCODE_A */}
	cmd := ev.ToCommand()
	if cmd.Kind != CmdKeyCommand || cmd.Text != "select_all" {
		t.Errorf("期望显式键名 select_all, got kind=%d text=%q", cmd.Kind, cmd.Text)
	}
}

func TestUnknownKindIsIgnored(t *testing.T) {
	ev := TextInputEvent{Kind: TextInputKind(99), Text: "x"}
	if got := ev.ToCommand().Kind; got != CmdUnknown {
		t.Errorf("未知 kind 应映射 CmdUnknown, got %d", got)
	}
}
