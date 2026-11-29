package skia

// 背景图链路回归：解析（size/position/repeat）与绘制（DrawLog 出现 bg-image）。

import (
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestParseBackgroundImageSrc(t *testing.T) {
	for _, tc := range []struct{ in, want string }{
		{`url(foo.png)`, "foo.png"},
		{`url("data:image/png;base64,AAA")`, "data:image/png;base64,AAA"},
		{`url('a b.png')`, "a b.png"},
		{`data:image/png;base64,AAA`, "data:image/png;base64,AAA"},
		{`none`, ""},
		{``, ""},
	} {
		if got := parseImageSrc(tc.in); got != tc.want {
			t.Errorf("parseImageSrc(%q)=%q want %q", tc.in, got, tc.want)
		}
	}
}

func TestParseBackgroundSize(t *testing.T) {
	cases := []struct {
		in       string
		kind     bgSizeKind
		w, h     float32
	}{
		{"auto", bgSizeAuto, 0, 0},
		{"cover", bgSizeCover, 0, 0},
		{"contain", bgSizeContain, 0, 0},
		{"100px 50px", bgSizeLength, 100, 50},
		{"50% 25%", bgSizePercent, 0.5, 0.25},
		{"100px", bgSizeLength, 100, 0}, // 单值高 auto
	}
	for _, tc := range cases {
		got := parseBackgroundSize(tc.in)
		if got.kind != tc.kind || got.w != tc.w || got.h != tc.h {
			t.Errorf("parseBackgroundSize(%q)={%v,%v,%v} want {%v,%v,%v}",
				tc.in, got.kind, got.w, got.h, tc.kind, tc.w, tc.h)
		}
	}
}

func TestParseBackgroundPosition(t *testing.T) {
	// center → (50%,50%)
	p := parseBackgroundPosition("center")
	if p.x.unit != bgPosPct || p.x.v != 0.5 || p.y.v != 0.5 {
		t.Errorf("center → x=%v/%v y=%v/%v", p.x.unit, p.x.v, p.y.unit, p.y.v)
	}
	// "left top" → (0,0)
	p = parseBackgroundPosition("left top")
	if p.x.v != 0 || p.y.v != 0 {
		t.Errorf("left top → (%v,%v)", p.x.v, p.y.v)
	}
	// "right bottom" → (1,1)
	p = parseBackgroundPosition("right bottom")
	if p.x.v != 1 || p.y.v != 1 {
		t.Errorf("right bottom → (%v,%v)", p.x.v, p.y.v)
	}
	// "10px 20px" → 像素
	p = parseBackgroundPosition("10px 20px")
	if p.x.unit != bgPosPx || p.x.v != 10 || p.y.v != 20 {
		t.Errorf("10px 20px → x=%v/%v y=%v/%v", p.x.unit, p.x.v, p.y.unit, p.y.v)
	}
	// "25% 75%" → 百分比
	p = parseBackgroundPosition("25% 75%")
	if p.x.unit != bgPosPct || p.x.v != 0.25 || p.y.v != 0.75 {
		t.Errorf("25%% 75%% → (%v,%v)", p.x.v, p.y.v)
	}
}

func TestParseBackgroundRepeat(t *testing.T) {
	for _, tc := range []struct {
		in   string
		want bgRepeat
	}{
		{"repeat", bgRepeatTile}, {"no-repeat", bgRepeatNone},
		{"repeat-x", bgRepeatX}, {"repeat-y", bgRepeatY},
	} {
		if got := parseBackgroundRepeat(tc.in); got != tc.want {
			t.Errorf("parseBackgroundRepeat(%q)=%v want %v", tc.in, got, tc.want)
		}
	}
}

func TestBgTileSize(t *testing.T) {
	// 100x50 图，容器 200x100
	tw, th := bgTileSize(bgSize{kind: bgSizeCover}, 200, 100, 100, 50)
	if tw != 200 || th != 100 {
		t.Errorf("cover → %vx%v want 200x100", tw, th)
	}
	tw, th = bgTileSize(bgSize{kind: bgSizeContain}, 200, 100, 100, 100)
	if tw != 100 || th != 100 {
		t.Errorf("contain → %vx%v want 100x100", tw, th)
	}
	tw, th = bgTileSize(bgSize{kind: bgSizePercent, w: 0.5, h: 0.5}, 200, 100, 100, 50)
	if tw != 100 || th != 50 {
		t.Errorf("50%% → %vx%v want 100x50", tw, th)
	}
}

// bgTemplate 构造一个带背景图的 div。
func bgTemplate(src, size, position, repeat string) gxscene.Template {
	return gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpAttr, Key: "width", Arg: "200"},
		{Code: gxscene.OpAttr, Key: "height", Arg: "100"},
		{Code: gxscene.OpAttr, Key: "background-image", Arg: "url(" + src + ")"},
		{Code: gxscene.OpAttr, Key: "background-size", Arg: size},
		{Code: gxscene.OpAttr, Key: "background-position", Arg: position},
		{Code: gxscene.OpAttr, Key: "background-repeat", Arg: repeat},
		{Code: gxscene.OpClose},
	}}
}

func TestBackgroundImageDrawsOp(t *testing.T) {
	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 300, Height: 200}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	src := testDataURI(t, 40, 30)
	if err := w.Draw(gxscene.Render(bgTemplate(src, "cover", "center", "no-repeat")).Root()); err != nil {
		t.Fatal(err)
	}
	found := false
	for _, op := range w.DrawLog() {
		if op.Kind == "bg-image" {
			found = true
		}
	}
	if !found {
		t.Fatalf("背景图应产生 bg-image 绘制记录, log=%v", w.DrawLog())
	}
}

func TestBackgroundImageInvalidSrcSafe(t *testing.T) {
	w := NewWindow()
	if err := w.Open(gxapp.WindowConfig{Width: 300, Height: 200}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(gxscene.Render(bgTemplate("data:image/png;base64,bm90LWFuLWltYWdl", "", "", "")).Root()); err != nil {
		t.Fatal(err)
	}
	for _, op := range w.DrawLog() {
		if op.Kind == "bg-image" {
			t.Fatalf("坏 src 不应画 bg-image, log=%v", w.DrawLog())
		}
	}
}

func TestBackgroundImageParseFromProps(t *testing.T) {
	s := parseStyle(map[string]any{
		"background-image":    `url(x.png)`,
		"background-size":     "cover",
		"background-position": "center",
		"background-repeat":   "no-repeat",
	})
	if s.bgImage.src != "x.png" || s.bgImage.size.kind != bgSizeCover || s.bgImage.repeat != bgRepeatNone {
		t.Errorf("parseStyle 背景图解析错误: %+v", s.bgImage)
	}
}
