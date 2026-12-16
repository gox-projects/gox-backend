package androidbackend

// 该文件的类型与逻辑是平台无关的文本输入语义适配，不加 `//go:build android`，
// 以便在 linux 下完整单测（与 touch_gate.go 同构；window/backend/renderer/clock
// 才依赖 JNI/cgo 而带 tag）。
//
// 阶段 7：把 Android 的 TextInputEvent 无损映射到与桌面 text_input::TextCommand
// 相同的语义命令集。生产端（Kotlin InputConnection → JNI）的 wire 结构保持不变：
// Kind/Text/Arg1/Arg2 字段与取值一个不动，仅在消费侧补一层语义适配。
// 这样 Android 与桌面共用"语义命令 → GoX widgets 编辑 API"的下游，而不需要
// 外部 Kotlin 仓配合改协议。

// TextInputEvent 是系统 IME 文本事件（对齐 TouchSink 的 sink 模式）。
// Kind 取值见 TextInput* 常量；Text 为 commitText 的内容或按键名。
//
// 注意：此结构由 Kotlin InputConnection 经 JNI 构造（生产端在外部仓），
// 字段布局是跨仓 wire 契约，禁止擅自增删字段或改变语义。
type TextInputEvent struct {
	Kind TextInputKind
	Text string
	Arg1 int // deleteSurroundingText(before) / keyCode
	Arg2 int // deleteSurroundingText(after)
}

type TextInputKind int

const (
	TextCommit       TextInputKind = 0 // 提交文本（commitText）
	TextDeleteAround TextInputKind = 1 // 删除光标前后字符
	TextKey          TextInputKind = 2 // 按键（回车/退格/方向键等）
)

// TextCommand 是与桌面 crate::text_input::TextCommand 语义对齐的 Go 侧命令集。
// offset 单位统一为 UTF-8 byte（与桌面 wire 一致），由 GoX 编辑边界转 rune 交给 Rope。
type TextCommand struct {
	Kind TextCommandKind
	Text string // Commit 的整串文本 / KeyCommand 的规范键名
	Arg1 int    // DeleteSurrounding.before；SetSelection.anchor
	Arg2 int    // DeleteSurrounding.after；SetSelection.head
}

type TextCommandKind int

const (
	CmdUnknown           TextCommandKind = iota // 未识别事件，消费方应忽略
	CmdCommit                                   // 整串提交（一次 ReplaceRange，禁止逐 rune）
	CmdDeleteSurrounding                        // 删除光标前后指定字节数
	CmdDeleteBackward                           // 语义退格（grapheme 边界由 GoX 判定）
	CmdDeleteForward                            // 语义删除
	CmdKeyCommand                               // 控制/快捷键命令（escape/enter/tab/方向键…）
)

// Android KeyEvent keyCode（仅列输入转义需要的键；值与 android.view.KeyEvent 一致）。
const (
	keycodeDel        = 67  // Backspace
	keycodeForwardDel = 112 // Delete
	keycodeEnter      = 66
	keycodeEscape     = 111
	keycodeTab        = 61
	keycodeDpadLeft   = 21
	keycodeDpadRight  = 22
	keycodeDpadUp     = 19
	keycodeDpadDown   = 20
	keycodeMoveHome   = 122
	keycodeMoveEnd    = 123
)

// ToCommand 把平台 TextInputEvent 无损转成统一 TextCommand。
// 转换是纯函数，不持有任何文本状态——与桌面红线一致：适配层只翻译，不改文本。
func (e TextInputEvent) ToCommand() TextCommand {
	switch e.Kind {
	case TextCommit:
		// 整串落地：commitText 的一次文本整体带出，禁止消费方逐 rune 模拟。
		return TextCommand{Kind: CmdCommit, Text: e.Text}
	case TextDeleteAround:
		// deleteSurroundingText(before, after)：Arg1/Arg2 为字节数（UTF-8 对齐）。
		return TextCommand{Kind: CmdDeleteSurrounding, Arg1: e.Arg1, Arg2: e.Arg2}
	case TextKey:
		// Text 优先用事件自带键名（Kotlin 若已给出），否则按 keyCode 归一。
		name := e.Text
		if name == "" {
			name = keyNameForCode(e.Arg1)
		}
		return TextCommand{Kind: keyCommandForCode(e.Arg1), Text: name}
	default:
		return TextCommand{Kind: CmdUnknown}
	}
}

// keyCommandForCode 把 Android keyCode 归一为桌面同款规范键名。
// 退格/删除映射为独立语义命令，其余映射为 key_command（与桌面 classify_key 对齐）。
func keyCommandForCode(code int) TextCommandKind {
	switch code {
	case keycodeDel:
		return CmdDeleteBackward
	case keycodeForwardDel:
		return CmdDeleteForward
	default:
		return CmdKeyCommand
	}
}

// keyNameForCode 返回规范键名，供 KeyCommand 的 Text 字段使用。
// 返回空串表示非受支持的键码（消费方可忽略）。
func keyNameForCode(code int) string {
	switch code {
	case keycodeDel:
		return "backspace"
	case keycodeForwardDel:
		return "delete"
	case keycodeEnter:
		return "enter"
	case keycodeEscape:
		return "escape"
	case keycodeTab:
		return "tab"
	case keycodeDpadLeft:
		return "left"
	case keycodeDpadRight:
		return "right"
	case keycodeDpadUp:
		return "up"
	case keycodeDpadDown:
		return "down"
	case keycodeMoveHome:
		return "home"
	case keycodeMoveEnd:
		return "end"
	default:
		return ""
	}
}
