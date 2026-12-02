//go:build js && wasm

// e2e/main.go：浏览器端 E2E 探针。
//
// 用真实的 gxweb（syscall/js 驱动）渲染一棵注册了全量新事件的场景树，
// handler 把收到的 SyntheticEvent 字段序列化写入 window.__gxEvents。
// playwright 在真实 Chromium 里派发 DOM 事件后读取该对象做断言——覆盖 native
// 单测无法触及的 mapFiredEvent（js&&wasm 构建标签）字段提取逻辑。
package main

import (
	"encoding/json"
	"syscall/js"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	gxweb "github.com/gox-projects/gox-backend/web"
)

// captured 是单个事件被 handler 捕获后写入 window 的结构。
type captured struct {
	Type       string         `json:"type"`
	NativeName string         `json:"nativeName"`
	Data       map[string]any `json:"data"`
	Count      int            `json:"count"`
}

func main() {
	// window.__gxEvents：事件名 → 最近一次捕获的字段。
	events := js.Global().Get("Object").New()
	js.Global().Set("__gxEvents", events)

	counts := map[string]int{}

	// record 返回一个 handler：把合成事件的 Data 全量序列化写回 window。
	record := func(name string) func(gxscene.EventContext) {
		return func(ctx gxscene.EventContext) {
			counts[name]++
			se := ctx.Synthetic
			data := map[string]any{}
			for k, v := range se.Data {
				data[k] = toJSValue(v)
			}
			c := captured{
				Type:       string(se.Type),
				NativeName: se.NativeName,
				Data:       data,
				Count:      counts[name],
			}
			b, _ := json.Marshal(c)
			events.Set(name, string(b))
		}
	}

	// 覆盖所有新事件族 + 几个核心事件做回归。
	nativeNames := []string{
		"onDrop", "onDragStart", "onPaste", "onCopy", "onAnimationEnd",
		"onTransitionEnd", "onTimeUpdate", "onCompositionUpdate",
		"onVisibilityChange", "onPageShow", "onWheel", "onKeyDown", "onPointerDown",
		// CDP 原生输入链路（阶段 9）：page.mouse.click → 浏览器命中 → DOM click → wasm handler。
		"onClick", "onInput",
	}
	handlers := map[string]any{}
	for _, n := range nativeNames {
		handlers[n] = record(n)
	}

	// rebuildLocked 只遍历 root.Children 建元素，因此 root 必须是透明容器，
	// 带 handler 的目标节点作为其子节点。否则目标节点不会被 build，监听也不会注册。
	target := &gxscene.Node{
		Type:     gxscene.NodeDiv,
		Kind:     "div",
		ID:       2,
		Props:    map[string]any{"width": 200, "height": 200},
		Handlers: handlers,
	}
	root := &gxscene.Node{
		Type:     gxscene.NodeDiv,
		Kind:     "#frag",
		ID:       1,
		Children: []*gxscene.Node{target},
	}

	w := gxweb.MustOpen("#root")
	if err := w.Open(gxapp.DefaultConfig()); err != nil {
		js.Global().Set("__gxError", err.Error())
		js.Global().Set("__gxReady", true)
		return
	}
	if err := w.Draw(root); err != nil {
		js.Global().Set("__gxError", err.Error())
		js.Global().Set("__gxReady", true)
		return
	}

	// 通知 playwright：场景已渲染、监听已注册。
	js.Global().Set("__gxReady", true)

	// 保持 wasm 运行（事件监听由浏览器线程回调）。
	<-make(chan struct{})
}

// toJSValue 把 Data 里的值归一成可 JSON 序列化的基础类型。
// TouchPoint 等结构在本次 E2E 不涉及，这里只处理数值/布尔/字符串切片。
func toJSValue(v any) any {
	switch x := v.(type) {
	case float64, float32, bool, string, int:
		return x
	case []any:
		return x
	default:
		// 兜底：用 JSON round-trip 转成通用结构，避免 json.Marshal 遇到不支持的类型。
		b, err := json.Marshal(v)
		if err != nil {
			return nil
		}
		var out any
		_ = json.Unmarshal(b, &out)
		return out
	}
}
