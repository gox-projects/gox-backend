package rustbackend

import (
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
