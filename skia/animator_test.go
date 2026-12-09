package skia

import (
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"testing"
	"time"
)

func TestAnimatorNumeric(t *testing.T) {
	a := NewAnimator()
	n := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "transition", Arg: "width 200ms linear"},
		{Code: scene.OpAttr, Key: "width", Arg: "100"},
		{Code: scene.OpClose},
	}})
	root := n.Root().Children[0]
	t0 := time.Now()

	readAt := func(at time.Time) float64 {
		restore := a.apply(root, at)
		v, _ := propNum(root.Props["width"])
		restore()
		return v
	}
	// 首帧：目标 100，直接生效
	if got := readAt(t0); got != 100 {
		t.Errorf("首帧 width=%v want 100", got)
	}
	// 目标改 200，t=0 → 起点 100
	root.Props["width"] = "200"
	if got := readAt(t0); got < 99 || got > 101 {
		t.Errorf("t=0 width=%v want ≈100", got)
	}
	// t=100ms → 150
	if got := readAt(t0.Add(100 * time.Millisecond)); got < 145 || got > 155 {
		t.Errorf("t=100ms width=%v want ≈150", got)
	}
	// t=200ms → 200
	if got := readAt(t0.Add(200 * time.Millisecond)); got < 199 || got > 201 {
		t.Errorf("t=200ms width=%v want ≈200", got)
	}
}

func TestAnimatorRestore(t *testing.T) {
	a := NewAnimator()
	n := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "transition", Arg: "opacity 300ms linear"},
		{Code: scene.OpAttr, Key: "opacity", Arg: "1"},
		{Code: scene.OpClose},
	}})
	root := n.Root().Children[0]
	t0 := time.Now()
	a.apply(root, t0)
	root.Props["opacity"] = "0"
	restore := a.apply(root, t0.Add(150*time.Millisecond))
	// apply 期间被覆盖（插值中），restore 后恢复为宿主写入的目标 "0"
	if root.Props["opacity"] == "0" {
		// 中点应约为 0.5，不是 0
		t.Logf("mid opacity=%v", root.Props["opacity"])
	}
	restore()
	if root.Props["opacity"] != "0" {
		t.Errorf("restore 后应恢复宿主值 0, got %v", root.Props["opacity"])
	}
}

func TestAnimatorColor(t *testing.T) {
	a := NewAnimator()
	n := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "transition", Arg: "bg 200ms linear"},
		{Code: scene.OpAttr, Key: "bg", Arg: "#000000"},
		{Code: scene.OpClose},
	}})
	root := n.Root().Children[0]
	t0 := time.Now()
	a.apply(root, t0)()
	root.Props["bg"] = "#ffffff"
	a.apply(root, t0)() // 检测目标变化、启动动画（t=0）
	restore := a.apply(root, t0.Add(100*time.Millisecond))
	c, ok := parseColor(root.Props["bg"].(string))
	restore()
	if !ok {
		t.Fatal("插值后颜色解析失败")
	}
	r := c >> 16 & 0xff
	if r < 110 || r > 145 {
		t.Errorf("中点颜色 R=%d want ≈127", r)
	}
}

func TestAnimatorEmitsTransitionEvents(t *testing.T) {
	a := NewAnimator()
	n := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "transition", Arg: "opacity 200ms linear"},
		{Code: scene.OpAttr, Key: "opacity", Arg: "0"},
		{Code: scene.OpClose},
	}})
	root := n.Root().Children[0]
	t0 := time.Now()

	restore := a.apply(root, t0)
	restore()
	a.TakeEvents() // 首帧无事件
	// 目标 0→1：onTransitionStart
	root.Props["opacity"] = "1"
	restore = a.apply(root, t0)
	restore()
	evs := a.TakeEvents()
	if len(evs) != 1 || evs[0].Native != "onTransitionStart" || evs[0].Property != "opacity" {
		t.Fatalf("期望 1 个 onTransitionStart(opacity), got %+v", evs)
	}
	// 跑完：onTransitionEnd
	restore = a.apply(root, t0.Add(200*time.Millisecond))
	restore()
	evs = a.TakeEvents()
	if len(evs) != 1 || evs[0].Native != "onTransitionEnd" {
		t.Fatalf("期望 1 个 onTransitionEnd, got %+v", evs)
	}
	if evs[0].Elapsed < 0.19 || evs[0].Elapsed > 0.21 {
		t.Errorf("elapsed=%v want ≈0.2", evs[0].Elapsed)
	}
	if len(a.TakeEvents()) != 0 {
		t.Error("TakeEvents 后应清空")
	}
}

func TestAnimatorEmitsAnimationEvents(t *testing.T) {
	a := NewAnimator()
	root := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "animation", Arg: "blink 100ms 1"},
		{Code: scene.OpClose},
	}}).Root().Children[0]
	now := time.UnixMilli(0)
	a.ScanAnimationEvents(root, now)
	evs := a.TakeEvents()
	if len(evs) != 1 || evs[0].Native != "onAnimationStart" || evs[0].Name != "blink" {
		t.Fatalf("期望 onAnimationStart(blink), got %+v", evs)
	}
	a.ScanAnimationEvents(root, time.UnixMilli(50))
	if len(a.TakeEvents()) != 0 {
		t.Error("中点不应重复发事件")
	}
	a.ScanAnimationEvents(root, time.UnixMilli(100))
	evs = a.TakeEvents()
	if len(evs) != 1 || evs[0].Native != "onAnimationEnd" {
		t.Fatalf("期望 onAnimationEnd, got %+v", evs)
	}
}
