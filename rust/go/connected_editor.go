package rustbackend

// connected_editor.go — 把 Rust InputEvent 转成 gox-core ConnectedEditor 的
// EditorCommand，并提供 LineBoxProvider（从 DebugAllBoxes 提取编辑器行盒）。
//
// 这两个函数让 app 装配层彻底零命中/零翻译代码：
//
//	ed := widgets.NewConnectedEditor(src, EditorLineBoxes(win), env)
//	win.SetDispatcher(func(ev rb.InputEvent) {
//	    if cmd, ok := rb.ToEditorCommand(ev); ok { ed.OnEvent(cmd) }
//	})
//
// 事件委托语义：点击命中父容器（绑了 onClick 的节点）后，LineBox 里带
// data-line 的行盒让 core 用坐标找到真实被点中的行，读行号 + PickColumn 算列。

import (
	"strconv"
	"strings"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

// EditorLineBoxes 返回一个 LineBoxProvider：从窗口的 DebugAllBoxes 快照里筛出
// gx-editor-row 行盒，class/data-line/x/y/w/h 全部来自渲染端全节点盒。
// 行号取 data-line（虚拟滚动下真实文档行号），不是可见顺序。
func EditorLineBoxes(win *Window) widgets.LineBoxProvider {
	return func() []widgets.LineBox {
		if win == nil {
			return nil
		}
		boxes := win.DebugAllBoxes()
		out := make([]widgets.LineBox, 0, len(boxes))
		for _, h := range boxes {
			cls, _ := h["class"].(string)
			if !strings.Contains(cls, "gx-editor-row") {
				continue
			}
			hh, _ := h["h"].(float64)
			ww, _ := h["w"].(float64)
			if hh <= 0 || ww <= 0 {
				continue
			}
			x, _ := h["x"].(float64)
			y, _ := h["y"].(float64)
			line := 0
			if s, ok := h["data-line"].(string); ok {
				if n, err := strconv.Atoi(s); err == nil {
					line = n
				}
			}
			out = append(out, widgets.LineBox{Line: line, X: x, Y: y, W: ww, H: hh})
		}
		return out
	}
}

// ToEditorCommand 把一条 Rust InputEvent 转成 ConnectedEditor 的动作命令。
// 返回 (cmd, ok)：ok=false 表示这不是编辑器输入（普通 button 点击等），
// 交给应用的通用分发。
//
// 覆盖：
//   - 文本命令（ime_commit/preedit/backspace/delete/key_command）→ EditorCmdText；
//   - pointer_down → EditorCmdPointer（Detail 连击：1 定位 / 2 选词 / 3 选行）；
//   - pointer_move + 左键按住 → EditorCmdPointerSel（拖拽扩展选区，由 app 传 dragging）；
//   - 方向键/Home/End → EditorCmdMove/Word/Home/End（Shift 扩展选区）；
//   - Enter → EditorCmdNewline，Tab → EditorCmdTab，Ctrl+Enter → EditorCmdRun。
func ToEditorCommand(ev InputEvent) (widgets.EditorCommand, bool) {
	// 文本编辑命令优先（复用 ToTextCommand 的归一逻辑）。
	if tc, ok := ToTextCommand(ev); ok {
		return widgets.EditorCommand{Kind: widgets.EditorCmdText, TextCommand: tc}, true
	}

	shift := strings.Contains(ev.Mods, "shift")
	ctrl := strings.Contains(ev.Mods, "ctrl")

	switch ev.Kind {
	case "pointer_down":
		detail := ev.Detail
		if detail < 1 {
			detail = 1
		}
		return widgets.EditorCommand{
			Kind:   widgets.EditorCmdPointer,
			X:      float64(ev.X),
			Y:      float64(ev.Y),
			Detail: detail,
			Shift:  shift,
		}, true
	case "pointer_up":
		// 结束拖拽由 app 复位 dragging；这里不产生编辑动作。
		return widgets.EditorCommand{}, false
	case "wheel":
		return widgets.EditorCommand{}, false // 滚动由 app/渲染端自治
	case "key":
		return keyToEditorCommand(ev, shift, ctrl)
	default:
		return widgets.EditorCommand{}, false
	}
}

// keyToEditorCommand 把非文本 key 事件转成编辑器移动/换行/运行命令。
// Ctrl+A/C/V/X/Z/Y、Escape、Backspace、Delete 已由 Rust 归一为 key_command，
// 走 EditorCmdText 分支；这里只处理剩下的导航键与应用命令。
func keyToEditorCommand(ev InputEvent, shift, ctrl bool) (widgets.EditorCommand, bool) {
	key := strings.ToLower(ev.Text)
	if key == "" {
		key = strings.ToLower(ev.Code)
	}
	cmd := widgets.EditorCommand{Shift: shift}
	switch key {
	case "enter", "numpadenter":
		if ctrl {
			cmd.Kind = widgets.EditorCmdRun
		} else {
			cmd.Kind = widgets.EditorCmdNewline
		}
		return cmd, true
	case "tab":
		cmd.Kind = widgets.EditorCmdTab
		return cmd, true
	case "arrowup":
		cmd.Kind, cmd.DLine = widgets.EditorCmdMove, -1
		return cmd, true
	case "arrowdown":
		cmd.Kind, cmd.DLine = widgets.EditorCmdMove, 1
		return cmd, true
	case "arrowleft":
		if ctrl {
			cmd.Kind, cmd.WordDir = widgets.EditorCmdMoveWord, -1
		} else {
			cmd.Kind, cmd.DCol = widgets.EditorCmdMove, -1
		}
		return cmd, true
	case "arrowright":
		if ctrl {
			cmd.Kind, cmd.WordDir = widgets.EditorCmdMoveWord, 1
		} else {
			cmd.Kind, cmd.DCol = widgets.EditorCmdMove, 1
		}
		return cmd, true
	case "home":
		cmd.Kind = widgets.EditorCmdHome
		return cmd, true
	case "end":
		cmd.Kind = widgets.EditorCmdEnd
		return cmd, true
	default:
		return widgets.EditorCommand{}, false
	}
}
