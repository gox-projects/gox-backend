package rustbackend

import (
	"encoding/json"
	"testing"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

// 覆盖 InputEvent → gox-core 中立 TextCommand 的转换契约，
// 保证装配层一行转换即可，不再各写逐字符/双重触发逻辑。

func TestToTextCommandCommit(t *testing.T) {
	ev := InputEvent{Kind: "ime_commit", Text: "中文输入法", SessionID: 3, Seq: 9, Revision: 12}
	cmd, ok := ToTextCommand(ev)
	if !ok {
		t.Fatal("ime_commit 应被识别为文本命令")
	}
	if cmd.Kind != widgets.CmdCommit || cmd.Text != "中文输入法" {
		t.Errorf("commit: kind=%q text=%q", cmd.Kind, cmd.Text)
	}
	if cmd.SessionID != 3 || cmd.Seq != 9 || cmd.Revision != 12 {
		t.Errorf("信封应透传: %+v", cmd)
	}
}

func TestToTextCommandKeyCommandFromEvent(t *testing.T) {
	// key_command 名在 Event（to_wire 约定），剪贴板载荷透传。
	ev := InputEvent{Kind: "key_command", Event: "paste", Text: "paste", ClipboardData: "粘贴内容"}
	cmd, ok := ToTextCommand(ev)
	if !ok {
		t.Fatal("key_command 应被识别")
	}
	if cmd.Command != "paste" || cmd.ClipboardData != "粘贴内容" {
		t.Errorf("key_command: command=%q clipboard=%q", cmd.Command, cmd.ClipboardData)
	}
}

// TestAllShortcutKeyCommands 验证 Rust classify_key 归一出的全部编辑快捷键
// （Ctrl+A/C/X/V/Z/Y）都能被 ToTextCommand 识别为 key_command 并透传子命令名。
// 这是桌面装配层（desktop-demo applyTextCommand）快捷键接线的协议层背书：
// 只要 ToTextCommand 识别，统一 ApplyTextCommand 就会执行对应编辑动作。
func TestAllShortcutKeyCommands(t *testing.T) {
	cmds := []string{"select_all", "copy", "cut", "paste", "undo", "redo"}
	for _, name := range cmds {
		// Rust to_wire 把 command 名同时写入 Event 与 Text。
		ev := InputEvent{Kind: "key_command", Event: name, Text: name}
		cmd, ok := ToTextCommand(ev)
		if !ok {
			t.Errorf("%s: key_command 应被识别", name)
			continue
		}
		if cmd.Kind != widgets.CmdKey || cmd.Command != name {
			t.Errorf("%s: kind=%q command=%q", name, cmd.Kind, cmd.Command)
		}
	}
}

func TestToTextCommandEventFallbackToText(t *testing.T) {
	// 兼容只写 Text 的旧版 to_wire。
	ev := InputEvent{Kind: "key_command", Event: "", Text: "select_all"}
	cmd, ok := ToTextCommand(ev)
	if !ok || cmd.Command != "select_all" {
		t.Errorf("应回退到 Text: ok=%v command=%q", ok, cmd.Command)
	}
}

func TestToTextCommandIgnoresNonText(t *testing.T) {
	for _, kind := range []string{"click", "wheel", "pointer_down", "focus", "resize"} {
		if _, ok := ToTextCommand(InputEvent{Kind: kind}); ok {
			t.Errorf("%s 不应被识别为文本命令", kind)
		}
	}
}

// TestToTextCommandPreeditRange 验证 ime_preedit 的候选选中区间从 wire 贯通：
// Rust 发 snake_case + UTF-8 byte offset，经 json 反序列化 + ToTextCommand 原样透传 byte。
// byte→rune 转换已按架构评审 §3.3 收敛到 Core 的集中转换层，不在适配层做。
func TestToTextCommandPreeditRange(t *testing.T) {
	// 模拟 Rust to_wire 的 snake_case JSON：preedit "nihao"，内部 sel byte [3,5)
	// （假设首字符是多字节场景，这里用 ASCII "abc" 更简单：byte 1..3 => rune 1..3）。
	wire := `{"kind":"ime_preedit","text":"abc","sel_start":1,"sel_end":3,"marked_start":-1,"marked_end":-1,"session_id":7,"seq":4}`
	var ev InputEvent
	if err := json.Unmarshal([]byte(wire), &ev); err != nil {
		t.Fatalf("反序列化失败: %v", err)
	}
	if ev.SelStart != 1 || ev.SelEnd != 3 {
		t.Fatalf("snake_case json tag 应正确填充 sel: start=%d end=%d", ev.SelStart, ev.SelEnd)
	}
	if ev.MarkedStart != -1 || ev.MarkedEnd != -1 {
		t.Fatalf("marked -1 应保留: start=%d end=%d", ev.MarkedStart, ev.MarkedEnd)
	}
	if ev.SessionID != 7 || ev.Seq != 4 {
		t.Fatalf("信封 json tag 应填充: sid=%d seq=%d", ev.SessionID, ev.Seq)
	}
	cmd, ok := ToTextCommand(ev)
	if !ok {
		t.Fatal("ime_preedit 应被识别")
	}
	if cmd.SelStart != 1 || cmd.SelEnd != 3 {
		t.Errorf("cmd sel byte want (1,3), got (%d,%d)", cmd.SelStart, cmd.SelEnd)
	}
	if cmd.MarkedStart != -1 || cmd.MarkedEnd != -1 {
		t.Errorf("cmd marked want (-1,-1), got (%d,%d)", cmd.MarkedStart, cmd.MarkedEnd)
	}
}

// TestToTextCommandPreeditRangeBytes 验证多字节 preedit 的 byte offset 原样透传，
// 不在适配层换算（转换集中在 Core）。byte→rune 的正确性由 Core 的 text_offset 测试保证。
func TestToTextCommandPreeditRangeBytes(t *testing.T) {
	// preedit "你hao"：byte [0,3) 原样透传（Core 会转成 rune[0,1)）。
	ev := InputEvent{Kind: "ime_preedit", Text: "你hao", SelStart: 0, SelEnd: 3}
	cmd, _ := ToTextCommand(ev)
	if cmd.SelStart != 0 || cmd.SelEnd != 3 {
		t.Errorf("适配层应原样透传 byte[0,3), got (%d,%d)", cmd.SelStart, cmd.SelEnd)
	}
	// -1 透传为 -1（无 sel）。
	ev2 := InputEvent{Kind: "ime_preedit", Text: "你hao", SelStart: -1, SelEnd: -1}
	cmd2, _ := ToTextCommand(ev2)
	if cmd2.SelStart != -1 || cmd2.SelEnd != -1 {
		t.Errorf("无 sel 应透传 -1, got (%d,%d)", cmd2.SelStart, cmd2.SelEnd)
	}
}
