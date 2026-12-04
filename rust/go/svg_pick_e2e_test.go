package rustbackend

// SVG 元素精确点击的端到端契约测试：
// 构造 SVG img 场景 → SerializeFrameBin(GRX) → gx_native_hit(C ABI)
// → Rust hit_click 读 ID 图反查 path_id → wire JSON → parseWireEvent → PathID。
// 走的是与生产鼠标点击完全相同的命中链（OffscreenProvider，无需窗口/X）。

import (
	"encoding/base64"
	"fmt"
	"testing"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

const svgPickE2ESVG = `<svg xmlns="http://www.w3.org/2000/svg" width="480" height="320" viewBox="0 0 480 320">
<rect id="bg" x="0" y="0" width="480" height="320" fill="#101018"/>
<path id="blob-a" d="M 30 60 C 100 20, 190 40, 180 120 C 170 200, 100 220, 55 190 C 15 160, 15 110, 30 60 Z" fill="#e8543f"/>
<path id="blob-b" d="M 160 100 C 250 70, 340 110, 330 190 C 320 260, 240 270, 190 230 C 150 195, 140 130, 160 100 Z" fill="#3d8bfd"/>
<path id="ring-c" d="M 400 160 m -45 0 a 45 45 0 1 0 90 0 a 45 45 0 1 0 -90 0" fill="none" stroke="#ffd23f" stroke-width="14"/>
</svg>`

func svgPickE2EScene() *scene.Node {
	src := "data:image/svg+xml;base64," + base64.StdEncoding.EncodeToString([]byte(svgPickE2ESVG))
	img := &scene.Node{
		Type: scene.NodeDiv, Kind: "img", ID: 2,
		Props: map[string]any{
			"src": src, "width": "480", "height": "320", "object-fit": "fill",
		},
		Handlers: map[string]any{"onClick": func() {}},
	}
	root := &scene.Node{
		Type: scene.NodeDiv, Kind: "div", ID: 1,
		Props:    map[string]any{"width": "480", "height": "320"},
		Children: []*scene.Node{img},
	}
	return root
}

func svgPickHitPathID(t *testing.T, x, y float32) string {
	t.Helper()
	frame, err := SerializeFrameBin(svgPickE2EScene(), 480, 320)
	if err != nil {
		t.Fatalf("SerializeFrameBin: %v", err)
	}
	wire := nativeHit(frame, 480, 320, 1.0, "click", x, y, "")
	if wire == "" {
		t.Fatalf("nativeHit 未命中 (%v,%v)", x, y)
	}
	ev, err := parseWireEvent(wire)
	if err != nil {
		t.Fatalf("parseWireEvent(%s): %v", wire, err)
	}
	return ev.PathID
}

func TestSVGPickNativeHitPathID(t *testing.T) {
	cases := []struct {
		name     string
		x, y     float32
		wantPath string
	}{
		{"blob-a 内部", 80, 120, "blob-a"},
		{"blob-b 内部", 260, 170, "blob-b"},
		{"重叠区 z 序上层", 172, 150, "blob-b"},
		{"stroke-only 环线", 400, 115, "ring-c"},
	}
	for _, c := range cases {
		t.Run(fmt.Sprintf("%s_(%v,%v)", c.name, c.x, c.y), func(t *testing.T) {
			got := svgPickHitPathID(t, c.x, c.y)
			if got != c.wantPath {
				t.Fatalf("path_id: got %q, want %q", got, c.wantPath)
			}
		})
	}
}

func TestSVGPickNativeHitMissOnBackground(t *testing.T) {
	// 环心空洞与背景都不可命中 SVG 图元（返回空 wire 或空 path_id）。
	for _, xy := range [][2]float32{{400, 160}, {460, 30}} {
		frame, err := SerializeFrameBin(svgPickE2EScene(), 480, 320)
		if err != nil {
			t.Fatal(err)
		}
		wire := nativeHit(frame, 480, 320, 1.0, "click", xy[0], xy[1], "")
		if wire != "" {
			ev, err := parseWireEvent(wire)
			if err == nil && ev.PathID != "" {
				t.Fatalf("背景 (%v,%v) 不应命中 SVG 图元，got path_id=%q", xy[0], xy[1], ev.PathID)
			}
		}
	}
}
