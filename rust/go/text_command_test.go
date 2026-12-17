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

// TestByteOffsetToRune 验证 UTF-8 byte offset → rune offset 边界转换：
// preedit "你hao" 的 byte 3 对应 rune 1（"你"占 3 字节），byte 4 对应 rune 2。
func TestByteOffsetToRune(t *testing.T) {
	s := "你hao"
	cases := []struct {
		off  int32
		want int
	}{
		{-1, -1}, // 未提供原样保留
		{0, 0},
		{3, 1},  // "你" = 3 bytes = 1 rune
		{4, 2},  // "你h" = 4 bytes = 2 runes
		{99, 4}, // 超长夹紧到 rune 总数
	}
	for _, c := range cases {
		if got := byteOffsetToRune(s, c.off); got != c.want {
			t.Errorf("byteOffsetToRune(%q,%d)=%d, want %d", s, c.off, got, c.want)
		}
	}
}

// TestToTextCommandPreeditRange 验证 ime_preedit 的候选选中区间从 wire 贯通：
// Rust 发 snake_case + UTF-8 byte offset，经 json 反序列化 + ToTextCommand 转成 rune。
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
		t.Errorf("cmd sel rune want (1,3), got (%d,%d)", cmd.SelStart, cmd.SelEnd)
	}
	if cmd.MarkedStart != -1 || cmd.MarkedEnd != -1 {
		t.Errorf("cmd marked want (-1,-1), got (%d,%d)", cmd.MarkedStart, cmd.MarkedEnd)
	}
}

// TestToTextCommandPreeditRangeBytes 验证多字节 preedit 的 byte→rune 在转换中生效。
func TestToTextCommandPreeditRangeBytes(t *testing.T) {
	// preedit "你hao"：byte [0,3) = rune [0,1)（选中"你"）。
	ev := InputEvent{Kind: "ime_preedit", Text: "你hao", SelStart: 0, SelEnd: 3}
	cmd, _ := ToTextCommand(ev)
	if cmd.SelStart != 0 || cmd.SelEnd != 1 {
		t.Errorf("多字节 preedit byte[0,3) 应转 rune[0,1), got (%d,%d)", cmd.SelStart, cmd.SelEnd)
	}
	// -1 透传为 -1（无 sel）。
	ev2 := InputEvent{Kind: "ime_preedit", Text: "你hao", SelStart: -1, SelEnd: -1}
	cmd2, _ := ToTextCommand(ev2)
	if cmd2.SelStart != -1 || cmd2.SelEnd != -1 {
		t.Errorf("无 sel 应透传 -1, got (%d,%d)", cmd2.SelStart, cmd2.SelEnd)
	}
}
