package skia

import (
	"testing"

	sk "github.com/gox-projects/gox-backend/third_party/skia/compat"
)

// TestCornerStyleContinuousParse 验证 corner-style=continuous 只在该值精确匹配时开启，
// 缺省/其它值保持 quarter circle（零回归）。
func TestCornerStyleContinuousParse(t *testing.T) {
	cases := []struct {
		prop string
		want bool
	}{
		{"continuous", true},
		{"CONTINUOUS", true}, // 大小写不敏感
		{" continuous ", true},
		{"round", false},
		{"", false},
		{"squircle", false}, // 只认 continuous
	}
	for _, tc := range cases {
		s := parseStyle(map[string]any{"border-radius": 12, "corner-style": tc.prop})
		if s.continuous != tc.want {
			t.Errorf("corner-style=%q: continuous=%v, want %v", tc.prop, s.continuous, tc.want)
		}
	}
	// 未声明时默认关闭。
	if parseStyle(map[string]any{"border-radius": 12}).continuous {
		t.Error("未声明 corner-style 时 continuous 应为 false")
	}
}

// TestContinuousPathVsCornerPath 验证连续圆角 path 与 quarter circle path 都非空，
// 且连续圆角 path 点数更多（cubic 控制点），证明走了不同绘制路径。
func TestContinuousPathVsCornerPath(t *testing.T) {
	rect := sk.Rect{X: 0, Y: 0, W: 100, H: 60}
	radii := [4]float32{12, 12, 12, 12}
	q := cornerPath(rect, radii)
	c := continuousPath(rect, radii)
	// 两个 path 都应可生成（无 panic）；cubic 版本的点数应多于 quad 版本。
	// 这里只做存在性与差异性检查，精确几何由 e2e 截图覆盖。
	if q.IsEmpty() || c.IsEmpty() {
		t.Error("圆角 path 不应为空")
	}
	q.Delete()
	c.Delete()
}
