package skia

import (
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"math"
	"testing"
	"time"
)

// spring transition 段被 parseTransition 正确识别，且逗号不被误切。
func TestParseTransitionSpring(t *testing.T) {
	items := parseTransition("opacity spring(snappy), width spring(180,18,1), bg 200ms ease")
	if len(items) != 3 {
		t.Fatalf("段数=%d want 3: %+v", len(items), items)
	}
	if !items[0].spring.Valid() || items[0].property != "opacity" {
		t.Errorf("opacity spring 未识别: %+v", items[0])
	}
	if !items[1].spring.Valid() || items[1].property != "width" ||
		items[1].spring.Stiffness != 180 || items[1].spring.Damping != 18 || items[1].spring.Mass != 1 {
		t.Errorf("width spring(180,18,1) 未识别: %+v", items[1])
	}
	if items[2].spring.Valid() || items[2].property != "bg" || items[2].duration != 200 {
		t.Errorf("bg 200ms 应走 easing: %+v", items[2])
	}
}

// spring 数值动画：从旧值起跳、产生过冲、最终收敛到目标。
func TestAnimatorSpringNumeric(t *testing.T) {
	a := NewAnimator()
	n := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "transition", Arg: "width spring(bouncy)"},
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
	if got := readAt(t0); got != 100 {
		t.Errorf("首帧=%v want 100", got)
	}
	root.Props["width"] = "200"
	overshot := false
	max := 0.0
	for i := 0; i <= 100; i++ {
		v := readAt(t0.Add(time.Duration(i) * 10 * time.Millisecond))
		if v > max {
			max = v
		}
		if v > 201 {
			overshot = true
		}
		if math.IsNaN(v) {
			t.Fatal("spring 采样 NaN")
		}
	}
	if !overshot {
		t.Errorf("bouncy 应过冲, max=%v", max)
	}
	if got := readAt(t0.Add(5 * time.Second)); math.Abs(got-200) > 1 {
		t.Errorf("未收敛到 200: got=%v", got)
	}
}

// spring 打断：中途改目标时速度连续（位置不跳变），最终收敛到新目标。
func TestAnimatorSpringInterrupt(t *testing.T) {
	a := NewAnimator()
	n := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpAttr, Key: "transition", Arg: "width spring(snappy)"},
		{Code: scene.OpAttr, Key: "width", Arg: "0"},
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
	readAt(t0)
	root.Props["width"] = "100"
	before := readAt(t0.Add(120 * time.Millisecond))
	// 打断：目标改为 300，同帧位置应≈打断前位置（不跳变）。
	root.Props["width"] = "300"
	after := readAt(t0.Add(120 * time.Millisecond))
	if math.Abs(after-before) > 2 {
		t.Errorf("打断位置跳变: before=%v after=%v", before, after)
	}
	if got := readAt(t0.Add(5 * time.Second)); math.Abs(got-300) > 1 {
		t.Errorf("未收敛到新目标 300: got=%v", got)
	}
}
