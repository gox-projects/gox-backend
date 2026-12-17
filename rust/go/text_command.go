package rustbackend

// text_command.go — 把 Rust 统一文本输入事件（InputEvent）翻译成 gox-core 的
// 中立 TextCommand。这是各 app 装配层唯一需要写的一行转换，取代过去每个 app
// 手写的逐字符落地 / 双重触发 / Escape 关窗逻辑。
//
// 语义与 Rust 侧 text_input.rs::to_wire 对齐：
//   - ime_commit：文本在 Text，整串；
//   - ime_preedit：文本在 Text，空串=取消组字；
//   - backspace / delete：退格 / 前向删除；
//   - key_command：命令名在 Event（to_wire 同时写入 Text），剪贴板载荷在 ClipboardData。

import (
	"unicode/utf8"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

// byteOffsetToRune 把 UTF-8 byte offset 转成 rune offset（Core 内部统一 rune 口径）。
// off<0 原样返回（-1=未提供）；超出串长按 rune 总数夹紧。
func byteOffsetToRune(s string, off int32) int {
	if off < 0 {
		return -1
	}
	if off > int32(len(s)) {
		return len([]rune(s))
	}
	return utf8.RuneCountInString(s[:off])
}

// ToTextCommand 把一条 Rust InputEvent 转成中立 TextCommand。
// 返回 (cmd, ok)：ok=false 表示这不是文本命令，交给通用分发（点击/滚轮等）。
func ToTextCommand(ev InputEvent) (widgets.TextCommand, bool) {
	cmd := widgets.TextCommand{
		Kind:          ev.Kind,
		Text:          ev.Text,
		Command:       ev.Event, // key_command 名（select_all/copy/...）在 Event
		ClipboardData: ev.ClipboardData,
		SessionID:     ev.SessionID,
		Seq:           ev.Seq,
		Revision:      ev.Revision,
		// preedit 内部 sel 是相对 ev.Text 的 UTF-8 byte offset，在此边界转 rune。
		// -1（未提供）原样保留；Core 内部统一 rune 口径。
		SelStart:     byteOffsetToRune(ev.Text, ev.SelStart),
		SelEnd:       byteOffsetToRune(ev.Text, ev.SelEnd),
		MarkedStart:  int(ev.MarkedStart), // 文档级 byte offset；-1=由 Core 维护
		MarkedEnd:    int(ev.MarkedEnd),
		DeleteBefore: int(ev.DeleteBefore),
		DeleteAfter:  int(ev.DeleteAfter),
	}
	switch ev.Kind {
	case "ime_commit", "ime_preedit", "backspace", "delete":
		return cmd, true
	case "key_command":
		// 过滤掉非编辑类 key_command（由应用层自行处理），但保留全部编辑命令给适配器。
		if cmd.Command == "" {
			cmd.Command = ev.Text // 兼容只写 Text 的旧版 to_wire
		}
		return cmd, true
	default:
		return cmd, false
	}
}
