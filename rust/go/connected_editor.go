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
// 职责边界：后端只搬运原生事件与坐标，拖拽状态机由 core 的 ConnectedEditor 维护；
// 后端不持有 dragging，也不替 core 决定选区语义。

import (
	"strconv"
	"strings"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

// defaultEditorGutterWidth 是编辑器行号槽默认宽度（42px gutter + 8px gap）。
// 仅当行盒数据未提供 data-gutter 时回退；布局端可在行 div 上加 data-gutter 覆盖，
// 使主题/缩放/行号位数变化时无需改 core 命中算法。
const defaultEditorGutterWidth = 50.0

// EditorLineBoxes 返回一个 LineBoxProvider：从窗口的 DebugAllBoxes 快照里筛出
// gx-editor-row 行盒，class/data-line/x/y/w/h 全部来自渲染端全节点盒。
// 行号取 data-line（虚拟滚动下真实文档行号），不是可见顺序。
// data-line 缺失/非法直接跳过，不让错误布局数据伪装成第一行。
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
			hh, okH := h["h"].(float64)
			ww, okW := h["w"].(float64)
			if !okH || !okW || hh <= 0 || ww <= 0 {
				continue
			}
			x, _ := h["x"].(float64)
			y, _ := h["y"].(float64)

			// data-line 必须存在且能解析为整数，否则跳过此行盒。
			ls, ok := h["data-line"].(string)
			if !ok || ls == "" {
				continue
			}
			line, err := strconv.Atoi(ls)
			if err != nil {
				continue
			}

			// 行号槽宽度：优先取 box props 里的 data-gutter，缺省用常量。
			gutter := defaultEditorGutterWidth
			if props, ok := h["props"].(map[string]any); ok {
				if gs, ok := props["data-gutter"].(string); ok {
					if n, err := strconv.ParseFloat(gs, 64); err == nil && n >= 0 {
						gutter = n
					}
				}
			}

			// 行盒节点 nid（gx-editor-row 的 nid）→ 十进制串，供 core 与字级命中的
			// EditorCommand.HitOwnerID 做归属校验。debug box 的 nid 是 JSON 数字
			// （反序列化为 float64），用 %d 转整避免 "17.0" 这种串。
			nodeID := nodeIDFromBox(h["nid"])

			out = append(out, widgets.LineBox{
				Line: line, X: x, Y: y, W: ww, H: hh, GutterWidth: gutter,
				NodeID: nodeID,
			})
		}
		return out
	}
}

// nodeIDFromBox 把 debug box 的 nid 字段（JSON 数字/字符串）归一成十进制串。
// 缺失或非法返回空串——core 处 NodeID 为空时归属校验降级为仅看命中，不误伤。
func nodeIDFromBox(v any) string {
	switch n := v.(type) {
	case float64:
		if n <= 0 {
			return ""
		}
		return strconv.FormatUint(uint64(n), 10)
	case int:
		if n <= 0 {
			return ""
		}
		return strconv.Itoa(n)
	case string:
		return n
	default:
		return ""
	}
}

// ToEditorCommand 把一条 Rust InputEvent 转成 ConnectedEditor 的动作命令。
// 返回 (cmd, ok)：ok=false 表示这不是编辑器输入（普通 button 点击等），
// 交给应用的通用分发。
//
// 覆盖：
//   - 文本命令（ime_commit/preedit/backspace/delete/key_command）→ EditorCmdText；
//   - pointer_down → EditorCmdPointer（Detail 连击：1 定位 / 2 选词 / 3 选行，Shift 扩展）；
//   - pointer_move → EditorCmdPointerSel（拖拽扩展选区，由 core 内部 dragging 状态决定是否消费）；
//   - pointer_up → EditorCmdPointerUp（复位 core 拖拽状态机）；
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
			Kind:       widgets.EditorCmdPointer,
			X:          float64(ev.X),
			Y:          float64(ev.Y),
			Detail:     detail,
			Shift:      shift,
			CharIndex:  ev.CharIndex,
			HitNodeID:  ev.HitNodeID,
			HitOwnerID: ev.HitOwnerID,
			HitProbed:  ev.HitProbe,
		}, true
	case "pointer_move":
		return widgets.EditorCommand{
			Kind:       widgets.EditorCmdPointerSel,
			X:          float64(ev.X),
			Y:          float64(ev.Y),
			Shift:      shift,
			CharIndex:  ev.CharIndex,
			HitNodeID:  ev.HitNodeID,
			HitOwnerID: ev.HitOwnerID,
			HitProbed:  ev.HitProbe,
		}, true
	case "pointer_up":
		return widgets.EditorCommand{Kind: widgets.EditorCmdPointerUp}, true
	case "wheel":
		return widgets.EditorCommand{}, false // 滚动由 app/渲染端自治
	case "key":
		return keyToEditorCommand(ev, shift, ctrl)
	default:
		return widgets.EditorCommand{}, false
	}
}

// keyToEditorCommand 把非文本 key 事件转成编辑器移动/换行/运行命令。
// Ctrl+A/C/V/X/Z/Y、Escape、Backspace、Delete 已由 Rust 归一为 key_command/delete，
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
