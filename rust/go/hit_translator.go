package rustbackend

// hit_translator.go — 共享的指针连击计数翻译器（Input 双击选词 / 三击选行）。
//
// 背景：Rust/winit 无原生 dblclick，wire 的 InputEvent.detail 恒为 0，纯函数
// ToInputHit / ToEditorCommand 只能把 Detail clamp 到 1。连击计数属于装配层的
// 交互状态（时间 + 坐标），此前由 playground 的 inputBridge 手写维护，Input app
// 没有——导致单行 Input 双击/三击失效。
//
// 本文件把连击计数抽成 Input / Editor 共用的 translator：
//   - 内部维护 400ms 同点位（6px 容差）的连击状态，Shift 点击不累加；
//   - ToInputHit / ToEditorCommand 方法在纯函数基础上，把 pointer_down 的
//     Detail 覆盖为真实连击计数；core 据此做选词 / 选行。
// 纯函数仍保留（老调用方 / 无连击需求场景），行为不变。

import (
	"math"
	"strings"
	"time"

	widgets "github.com/robertpanvip/gox-core/widgets"
)

const (
	clickInterval = 400 * time.Millisecond // 连击判定时间窗
	clickSlop     = 6.0                    // 连击判定坐标容差（逻辑像素）
)

// HitTranslator 是有状态的指针翻译器，维护「连续 pointer_down」的连击计数。
// 每个 app 的 dispatcher 持有一个实例即可（非并发安全的交互状态，与 UI 线程一致）。
type HitTranslator struct {
	clickTime  time.Time
	clickX     float64
	clickY     float64
	clickCount int
}

// NewHitTranslator 创建一个连击翻译器。
func NewHitTranslator() *HitTranslator { return &HitTranslator{} }

// track 累加并返回本次 pointer_down 的连击计数：400ms 内同点位（±6px）连续且非
// Shift 时 +1，否则重置为 1。语义与 Editor 既有 inputBridge.updateClickCount 一致。
func (t *HitTranslator) track(ev InputEvent) int {
	now := time.Now()
	px, py := float64(ev.X), float64(ev.Y)
	if !strings.Contains(ev.Mods, "shift") &&
		now.Sub(t.clickTime) < clickInterval &&
		math.Abs(px-t.clickX) < clickSlop && math.Abs(py-t.clickY) < clickSlop {
		t.clickCount++
	} else {
		t.clickCount = 1
	}
	t.clickTime, t.clickX, t.clickY = now, px, py
	return t.clickCount
}

// ToInputHit 把 pointer 事件转成 InputHitCommand，并在 pointer_down 时填入连击计数。
// ok=false 表示非 Input 指针命中事件，交给其它分发。
func (t *HitTranslator) ToInputHit(ev InputEvent) (widgets.InputHitCommand, bool) {
	cmd, ok := ToInputHit(ev)
	if ok && ev.Kind == "pointer_down" {
		cmd.Detail = t.track(ev)
	}
	return cmd, ok
}

// ToEditorCommand 把 pointer 事件转成 EditorCommand，并在 pointer_down 时填入连击计数，
// 与 playground 原 inputBridge 手写逻辑一致——Editor / Input 从此共用同一套连击语义。
func (t *HitTranslator) ToEditorCommand(ev InputEvent) (widgets.EditorCommand, bool) {
	cmd, ok := ToEditorCommand(ev)
	if ok && ev.Kind == "pointer_down" && cmd.Kind == widgets.EditorCmdPointer {
		cmd.Detail = t.track(ev)
	}
	return cmd, ok
}
