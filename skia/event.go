package skia

// event.go：Skia 离屏后端的统一事件派发。
//
// Skia 本身没有事件循环——真实 GUI 集成层把平台原生事件（鼠标/键盘/IME/窗口
// 尺寸变化）转成这里的调用。本文件把「命中 → 构造统一合成事件 → 冒泡派发」这
// 一段收口，保证 onClick/onInput/onScroll/onSubmit/onResize 等在三端行为一致：
// 业务 handler 只读 gxscene.SyntheticEvent，不碰原生对象。
//
// 全部方法在锁外执行派发（handler 可能写 signal 触发重绘，重入 Draw 自锁会死锁）。

import (
	"strconv"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// FireEvent 把事件派发到指定节点并沿父链冒泡。nativeName 为 JSX 原样事件名
// （如 "onClick"），fields 为按事件类型约定的扩展字段（见 gxscene.EventField*）。
// 返回是否有 handler 被触发。
func (w *Window) FireEvent(node *gxscene.Node, nativeName string, x, y float64, raw any, fields map[string]any) bool {
	if node == nil {
		return false
	}
	se := gxscene.NewSyntheticEvent(nativeName, node, raw)
	se.X, se.Y = x, y
	for k, v := range fields {
		se.SetData(k, v)
	}
	return node.DispatchBubble(nativeName, gxscene.EventContext{Raw: raw, Synthetic: se})
}

// Click 在屏幕坐标 (x,y) 命中节点并派发 onClick；命中失败返回 false。
func (w *Window) Click(x, y float32) bool {
	node := w.HitTest(x, y)
	if node == nil {
		return false
	}
	return w.FireEvent(node, "onClick", float64(x), float64(y), nil, map[string]any{
		gxscene.EventFieldTargetID: nodeIDString(node),
	})
}

// Mouse 派发一个鼠标类事件（onMouseDown/onMouseUp/onMouseMove/onMouseEnter/onMouseLeave）
// 到 (x,y) 命中节点。button 为按键序号。
func (w *Window) Mouse(nativeName string, x, y float32, button int) bool {
	node := w.HitTest(x, y)
	if node == nil {
		return false
	}
	se := gxscene.NewSyntheticEvent(nativeName, node, nil)
	se.X, se.Y = float64(x), float64(y)
	se.Button = button
	return node.DispatchBubble(nativeName, gxscene.EventContext{Synthetic: se})
}

// Input 把控件的当前值派发到节点（onInput / onChange）。
func (w *Window) Input(node *gxscene.Node, nativeName, value string) bool {
	return w.FireEvent(node, nativeName, 0, 0, nil, map[string]any{
		gxscene.EventFieldValue: value,
		gxscene.EventFieldTargetID: nodeIDString(node),
	})
}

// Scroll 把滚动偏移派发到节点（onScroll）。
func (w *Window) Scroll(node *gxscene.Node, scrollTop, scrollLeft float64) bool {
	return w.FireEvent(node, "onScroll", 0, 0, nil, map[string]any{
		gxscene.EventFieldScrollTop: scrollTop,
		gxscene.EventFieldScrollLeft: scrollLeft,
		gxscene.EventFieldTargetID: nodeIDString(node),
	})
}

// Submit 派发表单提交事件（onSubmit）到节点。
func (w *Window) Submit(node *gxscene.Node) bool {
	return w.FireEvent(node, "onSubmit", 0, 0, nil, map[string]any{
		gxscene.EventFieldTargetID: nodeIDString(node),
	})
}

// Key 派发键盘事件（onKeyDown/onKeyUp/onKeyPress）到节点。
func (w *Window) Key(node *gxscene.Node, nativeName, key string, mods gxscene.Modifier) bool {
	if node == nil {
		return false
	}
	se := gxscene.NewSyntheticEvent(nativeName, node, nil)
	se.Key = key
	se.Mods = mods
	return node.DispatchBubble(nativeName, gxscene.EventContext{Synthetic: se})
}

// Resize 派发窗口尺寸变化事件（onResize）。这是全局事件：遍历整棵树，把所有
// 注册了 onResize 的节点都派发一遍（各自 handler 读 ViewSize() 拿新尺寸）。
// 返回收到事件的节点数。
func (w *Window) Resize(root *gxscene.Node, width, height float32) int {
	fields := map[string]any{
		gxscene.EventFieldWidth: float64(width),
		gxscene.EventFieldHeight: float64(height),
	}
	count := 0
	dispatchResize(root, fields, &count)
	return count
}

// dispatchResize 深度优先遍历，对注册 onResize 的节点派发。
func dispatchResize(n *gxscene.Node, fields map[string]any, count *int) {
	if n == nil {
		return
	}
	if n.Handler("onResize") != nil {
		se := gxscene.NewSyntheticEvent("onResize", n, nil)
		for k, v := range fields {
			se.SetData(k, v)
		}
		n.DispatchBubble("onResize", gxscene.EventContext{Synthetic: se})
		*count += 1
	}
	for _, c := range n.Children {
		dispatchResize(c, fields, count)
	}
}

// nodeIDString 把节点稳定 ID 转成字符串（事件字段统一用字符串形式）。
func nodeIDString(n *gxscene.Node) string {
	if n == nil {
		return ""
	}
	return strconv.FormatUint(uint64(n.ID), 10)
}
