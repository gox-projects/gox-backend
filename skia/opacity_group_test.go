package skia

import (
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
)

// 组透明度（CSS opacity 语义）：祖先节点的 opacity 必须作用于整棵子树，
// 而不只是节点自身绘制。router 包装节点正是把 opacity 写在无背景的 div 上，
// 子树页面才有可见的淡入。这些测试锁定该能力，防止回归成"节点自身 alpha"。

// sampleAt 从最近一帧 RGBA8888 像素中取 (x,y) 处的 RGBA。
func sampleAt(px []byte, w, x, y int) (r, g, b, a uint8) {
	i := (y*w + x) * 4
	return px[i], px[i+1], px[i+2], px[i+3]
}

// TestGroupOpacityBackground：一个 opacity=0.5 的容器包着红色背景子节点，
// 子节点应被父透明度稀释——中心像素不再是纯红。
func TestGroupOpacityBackground(t *testing.T) {
	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 80, Height: 80}); err != nil {
		t.Fatalf("Open: %v", err)
	}
	defer w.Close()

	red := elemNode("div", map[string]any{
		"width": 80, "height": 80, "bg": "#ff0000",
	})
	wrapper := elemNode("div", map[string]any{
		"width": 80, "height": 80, "opacity": "0.5",
	}, red)

	if err := w.Draw(wrapper); err != nil {
		t.Fatalf("Draw: %v", err)
	}
	r, g, b, _ := sampleAt(w.Pixels(), 80, 40, 40)
	// 白底 (255,255,255) 上叠加 50% 红：R 仍≈255，G/B 应≈127（被稀释）。
	// 若父 opacity 未作用于子树，子节点画纯红 → G/B≈0，落在此范围外。
	if int(g) < 90 || int(g) > 175 || int(b) < 90 || int(b) > 175 || int(r) < 200 {
		t.Fatalf("父 opacity=0.5 未作用于子背景：像素=(%d,%d,%d)，期望 G/B≈127", r, g, b)
	}
}

// TestGroupOpacityChain：多层祖先 opacity 相乘（0.5 × 0.5 = 0.25）。
func TestGroupOpacityChain(t *testing.T) {
	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 80, Height: 80}); err != nil {
		t.Fatalf("Open: %v", err)
	}
	defer w.Close()

	red := elemNode("div", map[string]any{"width": 80, "height": 80, "bg": "#000000"})
	mid := elemNode("div", map[string]any{"width": 80, "height": 80, "opacity": "0.5"}, red)
	top := elemNode("div", map[string]any{"width": 80, "height": 80, "opacity": "0.5"}, mid)

	if err := w.Draw(top); err != nil {
		t.Fatalf("Draw: %v", err)
	}
	_, g, _, _ := sampleAt(w.Pixels(), 80, 40, 40)
	// 白底上 25% 黑：G≈191；若只取最近一层 0.5 则≈127。
	if int(g) < 160 {
		t.Fatalf("祖先 opacity 未相乘：G=%d，期望 ~191（0.5×0.5）", g)
	}
}

// TestOwnOpacityStillApplies：节点自身 opacity 仍须生效（caret blink 等依赖此语义）。
func TestOwnOpacityStillApplies(t *testing.T) {
	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 80, Height: 80}); err != nil {
		t.Fatalf("Open: %v", err)
	}
	defer w.Close()

	red := elemNode("div", map[string]any{
		"width": 80, "height": 80, "bg": "#ff0000", "opacity": "0.5",
	})
	if err := w.Draw(red); err != nil {
		t.Fatalf("Draw: %v", err)
	}
	_, g, _, _ := sampleAt(w.Pixels(), 80, 40, 40)
	if int(g) > 180 {
		t.Fatalf("节点自身 opacity=0.5 应稀释背景：G=%d", g)
	}
}

// TestGroupOpacityText：父 opacity 应作用于子树文字（此前 paintText 完全没读 opacity）。
func TestGroupOpacityText(t *testing.T) {
	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 120, Height: 60}); err != nil {
		t.Fatalf("Open: %v", err)
	}
	defer w.Close()

	txt := textNode("A", map[string]any{"color": "#000000", "font-size": 40})
	wrapper := elemNode("div", map[string]any{
		"width": 120, "height": 60, "opacity": "0.15",
	}, txt)
	if err := w.Draw(wrapper); err != nil {
		t.Fatalf("Draw: %v", err)
	}
	// 统计明显偏暗的像素数：15% 黑字应很淡，纯黑字则大量像素接近 0。
	px := w.Pixels()
	dark := 0
	for i := 0; i < 120*60; i++ {
		if px[i*4] < 120 {
			dark++
		}
	}
	if dark > 200 {
		t.Fatalf("父 opacity=0.15 未作用于文字：暗像素=%d，期望很少", dark)
	}
}
