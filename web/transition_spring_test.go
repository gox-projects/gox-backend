package web

import "testing"

// spring 令牌被翻译成 CSS linear()；非 spring transition 原样保留。
func TestTransitionSpringCSS(t *testing.T) {
	cases := []struct {
		in      string
		wantHas string
		wantNot string
	}{
		{"opacity spring(snappy)", "linear(", "spring("},
		{"width spring(180,18) 300ms", "linear(", "spring(180,18)"},
		{"bg 200ms ease", "200ms ease", "linear("},
		{"opacity spring(snappy), bg 200ms ease", "linear(", ""},
		// widgets.button 按压反馈的实际 transition 串：第三段 transform spring 必须转换，
		// 前两段 ease 原样保留。
		{"bg 160ms ease, border 160ms ease, transform spring(snappy)", "transform linear(", "spring(snappy)"},
	}
	for _, c := range cases {
		got := transitionSpringCSS(c.in)
		if want := c.wantHas; want != "" && !contains(got, want) {
			t.Errorf("transitionSpringCSS(%q)=%q 缺少 %q", c.in, got, want)
		}
		if bad := c.wantNot; bad != "" && contains(got, bad) {
			t.Errorf("transitionSpringCSS(%q)=%q 仍含 %q", c.in, got, bad)
		}
	}
	// 生成结果必须是合法 linear()：含 0 起点、1 终点、百分号控制点。
	got := transitionSpringCSS("opacity spring(bouncy)")
	if !contains(got, "linear(0") || !contains(got, "%") {
		t.Errorf("linear() 结构异常: %s", got)
	}
}

// cssValue 对 transition 键走 spring 转换，对其它键不变。
func TestCssValueTransitionSpring(t *testing.T) {
	if got := cssValue("transition", "opacity spring(smooth)"); !contains(got, "linear(") {
		t.Errorf("cssValue transition 未转换: %s", got)
	}
	if got := cssValue("opacity", "0.5"); got != "0.5" {
		t.Errorf("cssValue opacity 被误改: %s", got)
	}
	if got := cssValue("width", "100"); got != "100px" {
		t.Errorf("cssValue width 被误改: %s", got)
	}
}

func contains(s, sub string) bool {
	if sub == "" {
		return true
	}
	for i := 0; i+len(sub) <= len(s); i++ {
		if s[i:i+len(sub)] == sub {
			return true
		}
	}
	return false
}
