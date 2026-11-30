package skia

import (
	"math"
	"testing"
)

func TestParsePositionInset(t *testing.T) {
	s := parseStyle(map[string]any{
		"position": "absolute", "top": 10, "left": "20px", "right": "auto", "bottom": 30,
	})
	if s.position != positionAbsolute {
		t.Fatalf("position = %v, want absolute", s.position)
	}
	if s.inset[0] != 10 || s.inset[3] != 20 || s.inset[2] != 30 {
		t.Errorf("inset(top,left,bottom) = %v,%v,%v", s.inset[0], s.inset[3], s.inset[2])
	}
	if !math.IsNaN(float64(s.inset[1])) {
		t.Errorf("inset[right] = %v, want auto(NaN)", s.inset[1])
	}
	// 默认 relative + 全 auto
	d := parseStyle(nil)
	if d.position != positionRelative {
		t.Error("默认 position 应为 relative")
	}
}

func TestParseOverflowScroll(t *testing.T) {
	for in, want := range map[string]overflowMode{
		"hidden": overflowHidden, "scroll": overflowScroll, "auto": overflowAuto,
		"visible": overflowVisible, "nonsense": overflowVisible,
	} {
		got := parseStyle(map[string]any{"overflow": in, "scroll-top": "42"}).overflow
		if got != want {
			t.Errorf("overflow=%q got %v want %v", in, got, want)
		}
	}
	s := parseStyle(map[string]any{"scroll-top": 42, "scroll-left": "7px"})
	if s.scrollTop != 42 || s.scrollLeft != 7 {
		t.Errorf("scroll = %v,%v want 42,7", s.scrollTop, s.scrollLeft)
	}
}

func TestParseTransform(t *testing.T) {
	tr := parseTransform("translate(10px, -4px) scale(1.5)")
	if tr.translateX != 10 || tr.translateY != -4 || tr.scale != 1.5 {
		t.Errorf("transform = %+v", tr)
	}
	tr2 := parseTransform("translateX(8) translateY(2)")
	if tr2.translateX != 8 || tr2.translateY != 2 || tr2.scale != 1 {
		t.Errorf("transform2 = %+v", tr2)
	}
}

func TestParseTransformScaleXY(t *testing.T) {
	// RN transform:[{scaleX:2},{scaleY:0.5}] 非等比缩放。
	tr := parseTransform("scaleX(2) scaleY(0.5)")
	if tr.scaleX != 2 || tr.scaleY != 0.5 || tr.scale != 1 {
		t.Errorf("scaleX/scaleY = %+v", tr)
	}
	// 单独 scaleX / scaleY 时另一分量保持 1。
	if a := parseTransform("scaleX(1.5)"); a.scaleX != 1.5 || a.scaleY != 1 {
		t.Errorf("scaleX only = %+v", a)
	}
	if b := parseTransform("scaleY(3)"); b.scaleY != 3 || b.scaleX != 1 {
		t.Errorf("scaleY only = %+v", b)
	}
	// CSS scale(sx, sy) 双参数：等比分量 scale=sx，scaleY 为比值。
	if c := parseTransform("scale(2, 4)"); c.scale != 2 || c.scaleY != 2 {
		t.Errorf("scale(2,4) = %+v", c)
	}
	// 与等比 scale 组合：最终 sx=scale*scaleX，sy=scale*scaleY。
	if d := parseTransform("scale(2) scaleX(3) scaleY(4)"); d.scale != 2 || d.scaleX != 3 || d.scaleY != 4 {
		t.Errorf("combo = %+v", d)
	}
}

func TestParseTransformRotate(t *testing.T) {
	// RN Animated.Image 排序箭头翻转：rotate(180deg)。
	tr := parseTransform("rotate(180deg)")
	if tr.rotate != 180 {
		t.Errorf("rotate(180deg): rotate=%v want 180", tr.rotate)
	}
	// rad / turn / 无单位（deg）与负值。
	for _, tc := range []struct {
		in   string
		want float32
	}{
		{"rotate(90)", 90},
		{"rotate(-45deg)", -45},
		{"rotate(3.14159rad)", 180},
		{"rotate(0.5turn)", 180},
	} {
		got := parseTransform(tc.in).rotate
		if diff := got - tc.want; diff < -1 || diff > 1 {
			t.Errorf("parseTransform(%q).rotate=%v want ~%v", tc.in, got, tc.want)
		}
	}
	// 与 translate/scale 共存不互相干扰。
	tr2 := parseTransform("translate(4px, 5px) rotate(90deg) scale(1.5)")
	if tr2.rotate != 90 || tr2.translateX != 4 || tr2.translateY != 5 || tr2.scale != 1.5 {
		t.Errorf("combo = %+v", tr2)
	}
}

func TestParseBoxShadow(t *testing.T) {
	sh, ok := parseBoxShadow("0 4px 12px 2px rgba(0,0,0,0.35)")
	if !ok {
		t.Fatal("解析失败")
	}
	if sh.offsetY != 4 || sh.blur != 12 || sh.spread != 2 {
		t.Errorf("shadow = %+v", sh)
	}
	a := sh.color >> 24 & 0xff
	if a < 80 || a > 95 {
		t.Errorf("alpha = %d want ~89", a)
	}
	// 简写：仅 offset + 颜色
	sh2, ok := parseBoxShadow("2 3 #000000")
	if !ok || sh2.offsetX != 2 || sh2.offsetY != 3 || sh2.blur != 0 || sh2.spread != 0 {
		t.Errorf("shadow2 = %+v ok=%v", sh2, ok)
	}
}

func TestParseTransition(t *testing.T) {
	trs := parseTransition("opacity 300ms ease, transform 200ms linear, width .4s ease-in-out")
	if len(trs) != 3 {
		t.Fatalf("len = %d want 3: %+v", len(trs), trs)
	}
	if trs[0].property != "opacity" || trs[0].duration != 300 || trs[0].easing != easeDefault {
		t.Errorf("trs[0] = %+v", trs[0])
	}
	if trs[1].property != "transform" || trs[1].duration != 200 || trs[1].easing != easeLinear {
		t.Errorf("trs[1] = %+v", trs[1])
	}
	if trs[2].duration != 400 || trs[2].easing != easeInOut {
		t.Errorf("trs[2] = %+v", trs[2])
	}
}

func TestEasing(t *testing.T) {
	if easingValue(easeLinear, 0.5) != 0.5 {
		t.Error("linear 0.5")
	}
	if v := easingValue(easeIn, 0.5); v > 0.2 {
		t.Errorf("ease-in 0.5 = %v too high", v)
	}
	if v := easingValue(easeOut, 0.5); v < 0.8 {
		t.Errorf("ease-out 0.5 = %v too low", v)
	}
	if v := easingValue(easeInOut, 0.5); math.Abs(float64(v-0.5)) > 0.01 {
		t.Errorf("ease-in-out 0.5 = %v", v)
	}
}

func TestParseColorAlpha(t *testing.T) {
	// rgba 带 alpha
	c, ok := parseColor("rgba(10, 20, 30, 0.5)")
	if !ok {
		t.Fatal("rgba 解析失败")
	}
	if c>>24&0xff < 125 || c>>24&0xff > 130 {
		t.Errorf("rgba alpha = %d", c>>24&0xff)
	}
}
