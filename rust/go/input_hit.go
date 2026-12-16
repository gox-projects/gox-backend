package rustbackend

// input_hit.go — 把 Rust pointer 事件（带字级命中）转成 gox-core 的 InputHitCommand。
//
// 与 ToEditorCommand 并列：单行 Input app 用本转换把点击精准落到输入框光标，
// 多行编辑器 app 仍用 ToEditorCommand。二者都只是「事件→中立命令」的薄转换，
// 编辑语义/命中反查全部在 gox-core widgets。

import (
	"strings"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

// ToInputHit 把一条 Rust InputEvent 转成 InputHitCommand。
// ok=false 表示这不是 Input 指针命中事件（文本命令/滚轮/按键等），交给其它分发。
//
// 字级命中字段从 wire 原样透传：
//   - HitNodeID：命中的文本节点 id，core 沿祖先链反查目标 Input 实例（跨框安全）；
//   - CharIndex：可见子串内的 rune 列，core 加窗口起点换算全文列；-1 回退几何命中；
//   - HitProbe：本次是否做过字级命中探测，core 据此决定是否允许回退焦点——
//     新后端 pointer_down/move 恒 true，命中的是非 Input 时必须返回 false；
//     老 wire 缺字段→false，才回退当前焦点（兼容）。
func ToInputHit(ev InputEvent) (widgets.InputHitCommand, bool) {
	shift := strings.Contains(ev.Mods, "shift")
	detail := ev.Detail
	if detail < 1 {
		detail = 1
	}
	switch ev.Kind {
	case "pointer_down":
		return widgets.InputHitCommand{
			Kind:       widgets.InputHitDown,
			HitNodeID:  ev.HitNodeID,
			CharIndex:  ev.CharIndex,
			X:          float64(ev.X),
			Shift:      shift,
			Detail:     detail,
			HitProbed:  ev.HitProbe,
			HitInputID: ev.HitInputID,
			HitInputX:  ev.HitInputX,
		}, true
	case "pointer_move":
		return widgets.InputHitCommand{
			Kind:       widgets.InputHitMove,
			HitNodeID:  ev.HitNodeID,
			CharIndex:  ev.CharIndex,
			X:          float64(ev.X),
			Shift:      shift,
			Detail:     detail,
			HitProbed:  ev.HitProbe,
			HitInputID: ev.HitInputID,
			HitInputX:  ev.HitInputX,
		}, true
	case "pointer_up":
		// pointer_up 由普通 input_json 发出，不带命中探测；只做聚焦/no-op。
		return widgets.InputHitCommand{Kind: widgets.InputHitUp}, true
	default:
		return widgets.InputHitCommand{}, false
	}
}
