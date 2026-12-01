package skia

import (
	"math"
	"strings"
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// gxTestConfig 构造测试窗口配置。
func gxTestConfig(w, h int) gxapp.WindowConfig {
	return gxapp.WindowConfig{Width: w, Height: h}
}

// firstTextOp 返回 DrawLog 里第一条名为 name 的 text 指令（Find 返回计数，这里要坐标）。
func firstTextOp(log DrawLog, name string) (DrawOp, bool) {
	for _, op := range log {
		if op.Kind == "text" && op.Name == name {
			return op, true
		}
	}
	return DrawOp{}, false
}

// 本文件验证桌面端补齐 Web 消费面的属性：font-weight 数值、text-align、
// line-height、white-space 折叠、z-index 绘制层级、pointer-events 命中豁免、
// cursor 透出。与 docs/STYLE.md 的三端消费矩阵保持一致。

func TestCssWeightBold(t *testing.T) {
	cases := map[string]bool{
		"bold": true, "BOLD": true, "bolder": true,
		"600": true, "700": true, "900": true, "600px": true,
		"normal": false, "400": false, "100": false, "lighter": false,
		"": false, "junk": false,
	}
	for in, want := range cases {
		if got := cssWeightBold(in); got != want {
			t.Errorf("cssWeightBold(%q) = %v, want %v", in, got, want)
		}
	}
}

func TestWeightPropPrecedence(t *testing.T) {
	// font-weight 在场时优先于 weight：500（medium）非粗体。
	if weightIsBoldFromProps(map[string]any{"font-weight": "500", "weight": "bold"}) {
		t.Error("font-weight 在场时应优先于 weight（500 非粗体）")
	}
	if !weightIsBoldFromProps(map[string]any{"weight": "700"}) {
		t.Error("weight=700 应为粗体（数值语义）")
	}
	if weightIsBoldFromProps(map[string]any{"font-weight": "400"}) {
		t.Error("font-weight=400 应为常规")
	}
	if weightIsBoldFromProps(nil) {
		t.Error("无 props 不为粗体")
	}
}

func TestInheritedStyleTextParity(t *testing.T) {
	n := boxNode("div", map[string]any{
		"text-align": "center", "line-height": "1.5", "white-space": "normal",
		"font-weight": "600",
	}, txtNode("hi", nil))
	eff := inheritedStyle(n, defaultTextStyle())
	if eff.align != 1 {
		t.Errorf("text-align:center → align=1, got %d", eff.align)
	}
	if eff.lineHeightFactor != 1.5 {
		t.Errorf("line-height:1.5 → factor=1.5, got %.2f", eff.lineHeightFactor)
	}
	if !whiteSpaceCollapses(eff.whiteSpace) {
		t.Errorf("white-space:normal 应折叠空白, got %q", eff.whiteSpace)
	}
	if !eff.bold {
		t.Error("font-weight:600 应为粗体")
	}
	if h := eff.lineH(); !near(h, 24, 0.01) {
		t.Errorf("16px × 1.5 = 24, got %.2f", h)
	}
	// px 值：line-height:30px
	eff2 := inheritedStyle(boxNode("div", map[string]any{"line-height": "30px"}, txtNode("x", nil)), defaultTextStyle())
	if eff2.lineHeightPx != 30 {
		t.Errorf("line-height:30px → px=30, got %.2f", eff2.lineHeightPx)
	}
}

func TestCollapseWhitespace(t *testing.T) {
	if got := collapseWhitespace("  a \t b\nc  "); got != "a b c" {
		t.Errorf("collapseWhitespace = %q, want %q", got, "a b c")
	}
	if !whiteSpaceCollapses("") || whiteSpaceCollapses("pre") || whiteSpaceCollapses("pre-wrap") || !whiteSpaceCollapses("nowrap") {
		t.Error("CSS 语义：默认/normal/nowrap 折叠，pre/pre-wrap 保留（需原样空白的组件须显式声明 pre）")
	}
}

// TestTextAlignCenterPaint：盒宽 200、内容 40（fixedMeasure 4 字 × 10px），
// text-align:center 时落笔 x = 80。
func TestTextAlignCenterPaint(t *testing.T) {
	root := boxNode("div", map[string]any{"width": 200, "height": 40, "text-align": "center"},
		txtNode("abcd", nil))
	w := NewWindow()
	if err := w.Open(gxTestConfig(200, 40)); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	op, ok := firstTextOp(w.log, "abcd")
	if !ok {
		t.Fatal("未找到 text 绘制指令")
	}
	// 内容宽 40，居中偏移 (200-8-40)/2 = 76（根 padding 4 → box.X=4，落笔 x=80）。
	if !near(op.X, 80, 1.0) {
		t.Errorf("center 落笔 x = %.1f, want ≈80", op.X)
	}
}

// TestLineHeightMeasureHeight：line-height:2 时 Yoga 文本行盒高度 = 32。
func TestLineHeightMeasureHeight(t *testing.T) {
	root := boxNode("div", map[string]any{"line-height": "2"}, txtNode("abcd", nil))
	cache := computeLayout(root, 200, 100, fixedMeasure)
	tb := cache[root.Children[0]]
	if !near(tb.H, 32, 0.5) {
		t.Errorf("line-height:2 行盒高 = %.1f, want 32", tb.H)
	}
}

// TestWhiteSpaceCollapsePaint：white-space:normal 时连续空格折叠进绘制与测量。
func TestWhiteSpaceCollapsePaint(t *testing.T) {
	root := boxNode("div", map[string]any{"white-space": "normal"}, txtNode("a   b", nil))
	w := NewWindow()
	if err := w.Open(gxTestConfig(120, 40)); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	if _, ok := firstTextOp(w.log, "a b"); !ok {
		t.Fatal("white-space:normal 未折叠空格")
	}
	// 默认（未设置 white-space）与浏览器 CSS 语义一致：折叠空白。需要原样空白的
	// 组件（编辑器代码行、终端）必须显式声明 white-space="pre"。
	root2 := boxNode("div", nil, txtNode("a   b", nil))
	w2 := NewWindow()
	if err := w2.Open(gxTestConfig(120, 40)); err != nil {
		t.Fatal(err)
	}
	defer w2.Close()
	if err := w2.Draw(root2); err != nil {
		t.Fatal(err)
	}
	if _, ok := firstTextOp(w2.log, "a b"); !ok {
		t.Error("默认应折叠空格（CSS normal 语义）")
	}
	if _, ok := firstTextOp(w2.log, "a   b"); ok {
		t.Error("默认不应保留连续空格")
	}
	// pre 显式声明时逐字节保留（含换行；绘制端按 \n 拆行落笔，测量端按行计高）。
	root3 := boxNode("div", map[string]any{"white-space": "pre"}, txtNode("a\tb\ncd", nil))
	w3 := NewWindow()
	if err := w3.Open(gxTestConfig(120, 80)); err != nil {
		t.Fatal(err)
	}
	defer w3.Close()
	if err := w3.Draw(root3); err != nil {
		t.Fatal(err)
	}
	if _, ok := firstTextOp(w3.log, "a\tb\ncd"); !ok {
		t.Error("pre 应逐字节保留文本（含换行符）")
	}
	// 文本盒高度应为两行（测量端按行数 × 行高计高）。
	cache3 := computeLayout(root3, 120, 80, fixedMeasure)
	tb3 := cache3[root3.Children[0]]
	if !near(tb3.H, 2*defaultTextStyle().lineH(), 1.0) {
		t.Errorf("pre 两行文本盒高度 = %.1f, want ≈%.1f", tb3.H, 2*defaultTextStyle().lineH())
	}
}

// TestZIndexPaintOrder：z-index 重排绘制顺序（布局不动），负值垫底、正值置顶。
func TestZIndexPaintOrder(t *testing.T) {
	mk := func(name string, z any) *gxscene.Node {
		return boxNode(name, map[string]any{"width": 50, "height": 20, "bg": "#112233", "z-index": z})
	}
	root := boxNode("div", nil, mk("a", 5), mk("b", nil), mk("c", -1))
	w := NewWindow()
	if err := w.Open(gxTestConfig(120, 120)); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	var order []string
	for _, op := range w.log {
		if op.Kind == "rect" {
			order = append(order, op.Name)
		}
	}
	// c(-1) 最先画，a(5) 最后画；b(0) 居中（与 a 同值组内保持文档序 b<a? 不——b=0 > a? a=5 > b=0）。
	want := []string{"c", "b", "a"}
	if strings.Join(order, ",") != strings.Join(want, ",") {
		t.Errorf("z-index 绘制顺序 = %v, want %v", order, want)
	}
}

// TestPointerEventsNoneSkipsHitbox：pointer-events:none 的节点不登记命中框，
// 仍绘制；后代节点照常命中（CSS 命中语义）。
func TestPointerEventsNoneSkipsHitbox(t *testing.T) {
	inner := boxNode("inner", map[string]any{"width": 30, "height": 10})
	pe := boxNode("pe-none", map[string]any{"width": 60, "height": 20, "pointer-events": "none"}, inner)
	plain := boxNode("plain", map[string]any{"width": 30, "height": 10})
	root := boxNode("div", map[string]any{"width": 120, "height": 60}, pe, plain)
	w := NewWindow()
	if err := w.Open(gxTestConfig(120, 60)); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	var names []string
	for _, h := range w.Hits() {
		names = append(names, h.Node.Kind)
	}
	for _, n := range names {
		if n == "pe-none" {
			t.Error("pointer-events:none 节点不应出现在命中框")
		}
	}
	foundInner, foundPlain := false, false
	for _, n := range names {
		if n == "inner" {
			foundInner = true
		}
		if n == "plain" {
			foundPlain = true
		}
	}
	if !foundInner || !foundPlain {
		t.Errorf("后代与普通节点应照常命中: %v", names)
	}
}

// TestHitBoxCursorExposed：cursor 属性透出到 HitBox.Cursor。
func TestHitBoxCursorExposed(t *testing.T) {
	btn := boxNode("btn", map[string]any{"width": 40, "height": 20, "cursor": "pointer"})
	root := boxNode("div", map[string]any{"width": 80, "height": 40}, btn)
	w := NewWindow()
	if err := w.Open(gxTestConfig(80, 40)); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	for _, h := range w.Hits() {
		if h.Node.Kind == "btn" && h.Cursor != "pointer" {
			t.Errorf("btn 命中框 cursor = %q, want pointer", h.Cursor)
		}
	}
}

// TestTextDecorationLineThrough：React Native 完成项用 textDecorationLine:"line-through"
// （Web 标准 text-decoration:line-through）。CSS 继承属性，写在父节点、由文本子节点继承。
// 三端需消费：Web 浏览器原生；Skia/Rust 需自行画横线。
func TestTextDecorationLineThrough(t *testing.T) {
	cases := map[string]bool{
		"line-through": true, "underline line-through": true,
		"LINE-THROUGH": true, "none": false, "underline": false, "": false,
	}
	for in, want := range cases {
		n := boxNode("div", map[string]any{"text-decoration": in}, txtNode("done", nil))
		eff := inheritedStyle(n, defaultTextStyle())
		if eff.strikethrough != want {
			t.Errorf("text-decoration=%q → strikethrough=%v, want %v", in, eff.strikethrough, want)
		}
	}
	// 继承：父节点声明，文本子节点（Props 空）应继承到删除线。
	parent := boxNode("div", map[string]any{"text-decoration": "line-through"}, txtNode("task", nil))
	txt := parent.Children[0]
	inherited := inheritedStyle(parent, defaultTextStyle())
	childEff := inheritedStyle(txt, inherited)
	if !childEff.strikethrough {
		t.Error("text-decoration 应从父节点继承到文本子节点")
	}
}

// TestTextDecorationLineThroughPaint：端到端验证删除线真的进入绘制日志。
// 父 div 声明 text-decoration:line-through，文本子节点继承；DrawLog 应含
// 一条 strikethrough 指令（修复前无此指令，测试失败）。
func TestTextDecorationLineThroughPaint(t *testing.T) {
	tpl := gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpAttr, Key: "text-decoration", Arg: "line-through"},
		{Code: gxscene.OpElem, Arg: "span"},
		{Code: gxscene.OpChildText, Arg: "done task"},
		{Code: gxscene.OpClose},
		{Code: gxscene.OpClose},
	}}
	w := NewWindow()
	app, err := gxapp.OpenWith(gxTestConfig(200, 60), w)
	if err != nil {
		t.Fatalf("OpenWith: %v", err)
	}
	defer app.Close()
	if err := app.Render(func() any { return gxscene.Render(tpl) }); err != nil {
		t.Fatalf("Render: %v", err)
	}
	found := false
	for _, op := range w.DrawLog() {
		if op.Kind == "strikethrough" && op.Name == "done task" {
			found = true
			if op.W <= 0 {
				t.Errorf("删除线宽度应 >0, got %.1f", op.W)
			}
		}
	}
	if !found {
		t.Errorf("DrawLog 应含 strikethrough 指令, log=%v", w.DrawLog())
	}
}

// TestBorderRadiusPercent：CSS/RN border-radius:"50%" 画圆形头像（Web 原生支持）。
// 与百分比尺寸同源：propNum/parse_px 不认 %，圆角退化为 0 → 头像变方块。
func TestBorderRadiusPercent(t *testing.T) {
	cases := map[string]float32{
		"50%": 50, "33.3%": 33.3, "100%": 100, "0%": 0,
	}
	for in, want := range cases {
		s := parseStyle(map[string]any{"border-radius": in})
		if s.radiusPct != want {
			t.Errorf("border-radius=%q → radiusPct=%v, want %v", in, s.radiusPct, want)
		}
	}
	// 数值/px 仍走绝对值路径，radiusPct 保持 NaN。
	for _, in := range []string{"12", "8px"} {
		s := parseStyle(map[string]any{"border-radius": in})
		if !math.IsNaN(float64(s.radiusPct)) {
			t.Errorf("border-radius=%q 应为绝对像素, radiusPct=%v", in, s.radiusPct)
		}
	}
}

// TestBorderRadiusPercentPaint：端到端验证百分比圆角进入绘制。
// 100×100 方块 border-radius:50% 应画出半径 50 的圆角（短边×50%）。
func TestBorderRadiusPercentPaint(t *testing.T) {
	tpl := gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpAttr, Key: "width", Arg: "100"},
		{Code: gxscene.OpAttr, Key: "height", Arg: "100"},
		{Code: gxscene.OpAttr, Key: "bg", Arg: "#ff0000"},
		{Code: gxscene.OpAttr, Key: "border-radius", Arg: "50%"},
		{Code: gxscene.OpClose},
	}}
	w := NewWindow()
	app, err := gxapp.OpenWith(gxTestConfig(200, 200), w)
	if err != nil {
		t.Fatalf("OpenWith: %v", err)
	}
	defer app.Close()
	if err := app.Render(func() any { return gxscene.Render(tpl) }); err != nil {
		t.Fatalf("Render: %v", err)
	}
	for _, op := range w.DrawLog() {
		if op.Kind == "rect" && op.Name == "div" {
			if op.Radius < 49 || op.Radius > 51 {
				t.Errorf("border-radius:50%% 的 100×100 方块应画 r≈50 圆角, got r=%.1f", op.Radius)
			}
			return
		}
	}
	t.Errorf("DrawLog 应含 div rect, log=%v", w.DrawLog())
}

// TestEdgeBorderParse：RN 列表分隔线写法 borderBottomWidth + borderColor（或 borderBottomColor）。
// GX 三端只认统一 border/border-width，忽略单边 → 商品列表行之间无分隔线。
func TestEdgeBorderParse(t *testing.T) {
	s := parseStyle(map[string]any{
		"border-bottom-width": "0.5", "border-color": "#cccccc",
	})
	if s.edgeW[2] != 0.5 {
		t.Errorf("border-bottom-width=0.5 → edgeW[bottom]=%v, want 0.5", s.edgeW[2])
	}
	if s.edgeC[2] != 0xffcccccc {
		t.Errorf("border-color 应作为单边默认色 → edgeC[bottom]=%#08x, want #cccccc", s.edgeC[2])
	}
	// borderBottomColor 单独覆盖该边，且 borderTopColor 不影响 bottom。
	s2 := parseStyle(map[string]any{
		"border-top-width": "1", "border-top-color": "#dbdada",
		"border-bottom-color": "#ff0000",
	})
	if s2.edgeW[0] != 1 || s2.edgeC[0] != 0xffdbdada {
		t.Errorf("top 边解析错误: edgeW[top]=%v edgeC[top]=%#08x", s2.edgeW[0], s2.edgeC[0])
	}
	if s2.edgeW[2] != 0 {
		t.Errorf("只声明 top width，bottom 不应有边框, edgeW[bottom]=%v", s2.edgeW[2])
	}
}

// TestEdgeBorderPaint：端到端验证单边边框进入绘制日志。
func TestEdgeBorderPaint(t *testing.T) {
	tpl := gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpAttr, Key: "width", Arg: "80"},
		{Code: gxscene.OpAttr, Key: "height", Arg: "20"},
		{Code: gxscene.OpAttr, Key: "border-bottom-width", Arg: "0.5"},
		{Code: gxscene.OpAttr, Key: "border-bottom-color", Arg: "#cccccc"},
		{Code: gxscene.OpClose},
	}}
	w := NewWindow()
	app, err := gxapp.OpenWith(gxTestConfig(200, 100), w)
	if err != nil {
		t.Fatalf("OpenWith: %v", err)
	}
	defer app.Close()
	if err := app.Render(func() any { return gxscene.Render(tpl) }); err != nil {
		t.Fatalf("Render: %v", err)
	}
	found := false
	for _, op := range w.DrawLog() {
		if op.Kind == "border-edge" && op.Name == "bottom" && op.W > 0 && op.H > 0 && op.H < 2 {
			found = true
		}
	}
	if !found {
		t.Errorf("DrawLog 应含 bottom 单边边框（细横条）, log=%v", w.DrawLog())
	}
}

// TestRNShadowProps：RN 拆分阴影 shadowColor/shadowOffset/{x,y}/shadowOpacity/shadowRadius
// （Shop-React-Native 卡片样式高频写法）。GX 三端只认统一 box-shadow，拆分写法被忽略 →
// 卡片阴影消失。应合成到 boxShadow：offset=(x,y), blur=radius, color alpha=opacity。
func TestRNShadowProps(t *testing.T) {
	s := parseStyle(map[string]any{
		"shadow-color":    "gray",
		"shadow-offset-x": "1.5",
		"shadow-offset-y": "1",
		"shadow-opacity":  "0.5",
		"shadow-radius":   "2",
	})
	if !s.hasShadow {
		t.Fatal("拆分阴影应合成 hasShadow=true")
	}
	if s.shadow.offsetX != 1.5 || s.shadow.offsetY != 1 {
		t.Errorf("offset 应为 (1.5, 1), got (%.1f, %.1f)", s.shadow.offsetX, s.shadow.offsetY)
	}
	if s.shadow.blur != 2 {
		t.Errorf("blur 应等于 shadow-radius=2, got %.1f", s.shadow.blur)
	}
	// color alpha = opacity(0..1) → 0..255；gray = 0x808080
	a := (s.shadow.color >> 24) & 0xff
	if a < 120 || a > 135 {
		t.Errorf("alpha 应≈128 (opacity 0.5), got %d (color=%#08x)", a, s.shadow.color)
	}
	// 统一 box-shadow 仍优先（显式 box-shadow 不被拆分覆盖）。
	s2 := parseStyle(map[string]any{
		"box-shadow":      "0 2px 4px 0 rgba(0,0,0,0.3)",
		"shadow-color":    "red",
		"shadow-offset-x": "5",
	})
	if s2.shadow.offsetX != 0 {
		t.Errorf("显式 box-shadow 应优先, offsetX=%v", s2.shadow.offsetX)
	}
}

// TestRNShadowPropsPaint：端到端验证拆分阴影进入绘制（shadow DrawOp）。
func TestRNShadowPropsPaint(t *testing.T) {
	tpl := gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpAttr, Key: "width", Arg: "100"},
		{Code: gxscene.OpAttr, Key: "height", Arg: "40"},
		{Code: gxscene.OpAttr, Key: "bg", Arg: "#ffffff"},
		{Code: gxscene.OpAttr, Key: "shadow-color", Arg: "gray"},
		{Code: gxscene.OpAttr, Key: "shadow-offset-x", Arg: "1.5"},
		{Code: gxscene.OpAttr, Key: "shadow-offset-y", Arg: "1"},
		{Code: gxscene.OpAttr, Key: "shadow-opacity", Arg: "0.5"},
		{Code: gxscene.OpClose},
	}}
	w := NewWindow()
	app, err := gxapp.OpenWith(gxTestConfig(200, 100), w)
	if err != nil {
		t.Fatalf("OpenWith: %v", err)
	}
	defer app.Close()
	if err := app.Render(func() any { return gxscene.Render(tpl) }); err != nil {
		t.Fatalf("Render: %v", err)
	}
	found := false
	for _, op := range w.DrawLog() {
		if op.Kind == "shadow" {
			found = true
		}
	}
	if !found {
		t.Errorf("DrawLog 应含 shadow 指令（拆分阴影合成）, log=%v", w.DrawLog())
	}
}

// TestBorderCornerRadiiParse：四角独立圆角 prop 解析，统一 radius 作默认。
func TestBorderCornerRadiiParse(t *testing.T) {
	s := parseStyle(map[string]any{
		"border-radius":              "4", // 统一默认
		"border-top-left-radius":     "8",
		"border-bottom-right-radius": "12px",
	})
	if !s.hasCorner {
		t.Fatal("有逐角声明时 hasCorner 应为 true")
	}
	// 索引 0..3 = TL/TR/BR/BL；未声明的 TR/BL 沿用统一 radius=4。
	want := [4]float32{8, 4, 12, 4}
	got := resolveCorners(s, 100, 100)
	if got != want {
		t.Errorf("resolveCorners=%v, want %v", got, want)
	}
	// 无逐角声明：四角全部等于统一 radius，且 hasCorner=false。
	s2 := parseStyle(map[string]any{"border-radius": "6"})
	if s2.hasCorner {
		t.Error("无逐角声明时 hasCorner 应为 false")
	}
	if g := resolveCorners(s2, 100, 100); g != [4]float32{6, 6, 6, 6} {
		t.Errorf("统一圆角应展开成四角 6, got %v", g)
	}
}

// TestBorderCornerRadiiPaint：端到端验证四角圆角进入绘制日志。
func TestBorderCornerRadiiPaint(t *testing.T) {
	tpl := gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpAttr, Key: "width", Arg: "100"},
		{Code: gxscene.OpAttr, Key: "height", Arg: "100"},
		{Code: gxscene.OpAttr, Key: "bg", Arg: "#ff0000"},
		{Code: gxscene.OpAttr, Key: "border-radius", Arg: "4"},
		{Code: gxscene.OpAttr, Key: "border-top-left-radius", Arg: "8"},
		{Code: gxscene.OpAttr, Key: "border-bottom-right-radius", Arg: "12"},
		{Code: gxscene.OpClose},
	}}
	w := NewWindow()
	app, err := gxapp.OpenWith(gxTestConfig(200, 200), w)
	if err != nil {
		t.Fatalf("OpenWith: %v", err)
	}
	defer app.Close()
	if err := app.Render(func() any { return gxscene.Render(tpl) }); err != nil {
		t.Fatalf("Render: %v", err)
	}
	for _, op := range w.DrawLog() {
		if op.Kind == "rect" && op.Name == "div" {
			if !op.CornerSet {
				t.Fatal("逐角圆角节点应记录 CornerSet=true")
			}
			want := [4]float32{8, 4, 12, 4}
			if op.Corners != want {
				t.Errorf("绘制 Corners=%v, want %v", op.Corners, want)
			}
			return
		}
	}
	t.Errorf("DrawLog 应含 div rect, log=%v", w.DrawLog())
}
