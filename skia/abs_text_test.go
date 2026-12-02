package skia

import "testing"

// 回归：文字节点自身 position:absolute + inset 必须生效。
// 旧实现 NodeText 分支直接 return（默认 Relative），left/top/right/bottom
// 全被忽略，浮层/胶囊内 absolute 文字落在父容器 flex 流原点。
// 与 Rust 后端 paint.rs 的同类修复同源，双端语义一致。

// TestAbsTextHonorsLeftTop：absolute 文字 left=30/top=10 应落在 (30,10)。
func TestAbsTextHonorsLeftTop(t *testing.T) {
	text := txtNode("胶囊文字", map[string]any{"position": "absolute", "left": 30, "top": 10})
	cap := boxNode("div", map[string]any{"width": 120, "height": 40, "overflow": "hidden"}, text)
	root := boxNode("div", map[string]any{}, cap)
	cache := computeLayout(root, 800, 600, fixedMeasure)
	r := cache[text]
	if !near(r.X, 30, 0.5) {
		t.Errorf("absolute left=30 应生效, got X=%.1f", r.X)
	}
	if !near(r.Y, 10, 0.5) {
		t.Errorf("absolute top=10 应生效, got Y=%.1f", r.Y)
	}
}

// TestAbsTextHonorsRightBottom：absolute 文字 right=10/bottom=5 应贴右下。
// fixedMeasure 口径：4 字符×10px=40 宽，行高固定 20px。
func TestAbsTextHonorsRightBottom(t *testing.T) {
	text := txtNode("胶囊文字", map[string]any{"position": "absolute", "right": 10, "bottom": 5})
	cap := boxNode("div", map[string]any{"width": 120, "height": 40, "overflow": "hidden"}, text)
	root := boxNode("div", map[string]any{}, cap)
	cache := computeLayout(root, 800, 600, fixedMeasure)
	r := cache[text]
	// 断言右/底边缘（不依赖测量行高的具体值）：右边缘=120-10=110，底边缘=40-5=35。
	if !near(r.X+r.W, 110, 0.5) {
		t.Errorf("absolute right=10 应生效, 右边缘=%.1f (X=%.1f W=%.1f) want=110", r.X+r.W, r.X, r.W)
	}
	if !near(r.Y+r.H, 35, 0.5) {
		t.Errorf("absolute bottom=5 应生效, 底边缘=%.1f (Y=%.1f H=%.1f) want=35", r.Y+r.H, r.Y, r.H)
	}
}
