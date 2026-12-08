package web

import (
	"strconv"
	"strings"
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestSelectionVars(t *testing.T) {
	bg, fg := selectionVars(`{"bg":"#b4d5fe","color":"#fff"}`)
	if bg != "#b4d5fe" || fg != "#fff" {
		t.Errorf("selectionVars bg/fg = %q/%q", bg, fg)
	}
	// background 作为 bg 别名。
	bg, fg = selectionVars(`{"background":"#264f78"}`)
	if bg != "#264f78" || fg != "" {
		t.Errorf("background 别名 bg/fg = %q/%q", bg, fg)
	}
	// 空/非法输入不产生变量。
	if bg, fg = selectionVars(""); bg != "" || fg != "" {
		t.Errorf("空输入应无变量: %q/%q", bg, fg)
	}
	if bg, fg = selectionVars("{bad"); bg != "" || fg != "" {
		t.Errorf("非法 JSON 应无变量: %q/%q", bg, fg)
	}
}

func TestSelectionKeyClassification(t *testing.T) {
	if !isSelectionKey("&::selection") || !isSelectionKey("::selection") {
		t.Error("伪元素选区键应被识别")
	}
	if isSelectionKey("&:selection") {
		t.Error("单冒号是伪状态，不应识别为伪元素")
	}
	if !isPseudoElementKey("&::selection") || isPseudoElementKey("&:hover") {
		t.Error("伪元素与伪状态前缀应严格区分")
	}
	if isStyleKey("&::selection") {
		t.Error("伪元素键不应被当成内联样式键")
	}
	if !strings.Contains(selectionGlobalCSS, "var("+selectionVarBg+")") ||
		!strings.Contains(selectionGlobalCSS, "::selection") {
		t.Errorf("全局规则应读取选区自定义属性: %q", selectionGlobalCSS)
	}
}

func TestFontFamilyPassthrough(t *testing.T) {
	if !isStyleKey("font-family") {
		t.Fatal("font-family 应被识别为内联样式键")
	}
	stack := "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"
	if got := cssValue("font-family", stack); got != stack {
		t.Errorf("字体栈应原样透传（不能加 px）: got %q", got)
	}
	if got := cssValue("font-family", "monospace"); got != "monospace" {
		t.Errorf("单个族名应原样透传: got %q", got)
	}
}

func TestCSSValueBoxShorthand(t *testing.T) {
	tests := []struct {
		key  string
		in   string
		want string
	}{
		{"padding", "8", "8px"},
		{"padding", "7 14", "7px 14px"},
		{"padding", "0 16 12 16", "0px 16px 12px 16px"},
		{"margin", "4 8", "4px 8px"},
		{"border-radius", "6 10", "6px 10px"},
		{"gap", "2 6", "2px 6px"},
		{"padding", "auto", "auto"}, // 非数值原样透传
		{"opacity", "0.5", "0.5"},   // 无量纲
		{"width", "100", "100px"},   // 普通长度
		{"color", "#fff", "#fff"},   // 颜色
	}
	for _, tc := range tests {
		if got := cssValue(tc.key, tc.in); got != tc.want {
			t.Errorf("cssValue(%q, %q) = %q, want %q", tc.key, tc.in, got, tc.want)
		}
	}
}

// TestExpandBoxShadowMatchesSkia 验证 Web 端 24 层展开与 Skia/Rust 端
// paintShadow 算法逐层一致：同一 token 两端算出相同的 expand 与 alpha 序列。
func TestExpandBoxShadowMatchesSkia(t *testing.T) {
	// "0 4px 16px 0 #00000040"：ox=0 oy=4 blur=16 spread=0 baseA=0x40=64
	got := expandBoxShadow("0 4px 16px 0 #00000040")
	layers := strings.Split(got, ", ")
	const L = 24
	if len(layers) != L {
		t.Fatalf("应展开 %d 层，got %d: %q", L, len(layers), got)
	}

	// 复刻 Skia paintShadow 公式，逐层比对。
	const baseA = 64.0
	const blur = 16.0
	const spread = 0.0
	for i := 1; i <= L; i++ {
		tt := float64(i) / L
		wantExpand := spread + blur*tt
		wantA := baseA * (1 - tt) / L * 1.8
		if wantA < 0 {
			wantA = 0
		} else if wantA > 255 {
			wantA = 255
		}

		// 期望形如 "0px 4px 0px 2.6667px rgba(0,0,0,0.0627)"
		// 只需确认该层包含正确的 expand（第 4 段）与 alpha（rgba 末段）。
		fields := strings.Fields(layers[i-1])
		if len(fields) < 5 {
			t.Fatalf("第 %d 层字段不足: %q", i, layers[i-1])
		}
		gotExpand := strings.TrimSuffix(fields[3], "px")
		if !approx(gotExpand, wantExpand) {
			t.Errorf("第 %d 层 expand: got %s, want %g", i, gotExpand, wantExpand)
		}
		wantAlpha := wantA / 255
		// fields[4] 形如 "rgba(0,0,0,0.0627)"，取最后一个逗号后的数字。
		rgbaParts := strings.Split(fields[4], ",")
		if len(rgbaParts) < 4 {
			t.Fatalf("第 %d 层 rgba 字段异常: %q", i, fields[4])
		}
		gotAlphaStr := strings.TrimSuffix(rgbaParts[3], ")")
		if !approx(gotAlphaStr, wantAlpha) {
			t.Errorf("第 %d 层 alpha: got %s, want %.4f", i, gotAlphaStr, wantAlpha)
		}
	}
}

// TestExpandBoxShadowPassthrough 多层串与非法串原样透传，避免二次展开。
func TestExpandBoxShadowPassthrough(t *testing.T) {
	multi := "0 1px 2px rgba(0,0,0,0.06), 0 4px 16px rgba(0,0,0,0.1)"
	if got := cssValue("box-shadow", multi); got != multi {
		t.Errorf("多层阴影应原样透传: got %q", got)
	}
	if got := cssValue("box-shadow", "garbage"); got != "garbage" {
		t.Errorf("非法阴影应原样透传: got %q", got)
	}
}

// approx 解析浮点字符串并比较（容差 1e-3）。
func approx(s string, want float64) bool {
	got, err := strconv.ParseFloat(s, 64)
	if err != nil {
		return false
	}
	d := got - want
	if d < 0 {
		d = -d
	}
	return d <= 1e-3
}

// TestGradientTextProp 验证三端统一的 gradient-text 语义开关识别：
// Web 后端据此把 bg 渐变裁到文字（background-clip:text + color:transparent），
// 与 Skia/Rust 的 shader 裁剪等价，编辑器因此不再依赖宿主 HTML 内联 CSS。
func TestGradientTextProp(t *testing.T) {
	for _, tc := range []struct {
		key    string
		isProp bool
	}{
		{"gradient-text", true},
		{"GRADIENT-TEXT", true},
		{"background", false},
		{"color", false},
	} {
		if got := isGradientTextProp(tc.key); got != tc.isProp {
			t.Errorf("isGradientTextProp(%q) = %v, want %v", tc.key, got, tc.isProp)
		}
	}
	for _, tc := range []struct {
		value string
		want  bool
	}{
		{"1", true}, {"true", true}, {"TRUE", true},
		{"0", false}, {"", false}, {"false", false},
	} {
		if got := gradientTextEnabled(tc.value); got != tc.want {
			t.Errorf("gradientTextEnabled(%q) = %v, want %v", tc.value, got, tc.want)
		}
	}
}

// TestStyleTargetPropGradientUsesImage 回归：bg=linear-gradient 必须映射到
// background-image，不能用 background 简写——后者会重置 background-clip，
// 导致 gradient-text 节点的渐变被画成背景块、文字被 color:transparent 藏掉。
func TestStyleTargetPropGradientUsesImage(t *testing.T) {
	grad := "linear-gradient(90deg, #c586c0 0ch 4ch, #d4d4d4 4ch 8ch)"
	if got := styleTargetProp("bg", grad); got != "background-image" {
		t.Errorf("bg 渐变应映射 background-image，got %q", got)
	}
	if got := styleTargetProp("bg", " #ff0000 "); got != "background-color" {
		t.Errorf("普通 bg 颜色应映射 background-color（不能写 background 简写，否则重置 background-* 子属性），got %q", got)
	}
	if got := styleTargetProp("bg", grad); got == "background" {
		t.Error("bg 渐变不得用 background 简写（会重置 background-clip）")
	}
	if got := styleTargetProp("bg", "radial-gradient(#f00,#00f)"); got != "background-image" {
		t.Errorf("bg 径向渐变应映射 background-image，got %q", got)
	}
}

// TestAnimationCSS 验证声明式 animation prop 被翻译成原生 CSS animation，
// 且非法值返回空串（调用方据此移除属性）。
func TestAnimationCSS(t *testing.T) {
	cases := []struct {
		in   string
		want string
	}{
		{"blink 1.06s infinite", "gx-blink 1.06s steps(1) infinite"},
		{"blink 1060ms", "gx-blink 1.06s steps(1) infinite"},
		{"blink 500ms 3", "gx-blink 0.5s steps(1) 3"},
		{"", ""},
		{"none", ""},
		{"pulse 1s", ""},
	}
	for _, c := range cases {
		if got := animationCSS(c.in); got != c.want {
			t.Errorf("animationCSS(%q) = %q, want %q", c.in, got, c.want)
		}
	}
}

// TestAnimationIsStyleKey 守护 animation / pointer-events 进入样式白名单，
// 确保两个新 prop 走 CSS 属性路径而非普通 DOM 属性。
func TestAnimationIsStyleKey(t *testing.T) {
	for _, k := range []string{"animation", "pointer-events", "ANIMATION"} {
		if !isStyleKey(k) {
			t.Errorf("isStyleKey(%q) 应为 true", k)
		}
	}
}

// ---------- 自定义关键帧 ----------

func TestKeyframesCSSNameStable(t *testing.T) {
	a := keyframesCSSName(`[{"offset":"0","props":{"opacity":"0"}}]`)
	b := keyframesCSSName(`[{"offset":"0","props":{"opacity":"0"}}]`)
	c := keyframesCSSName(`[{"offset":"0","props":{"opacity":"1"}}]`)
	if a != b {
		t.Errorf("相同内容 hash 应稳定: %q vs %q", a, b)
	}
	if a == c {
		t.Errorf("不同内容 hash 应不同")
	}
	if !strings.HasPrefix(a, "gx-kf-") {
		t.Errorf("帧名应有 gx-kf- 前缀: %q", a)
	}
}

func TestBuildKeyframesCSS(t *testing.T) {
	jsonText := `[{"offset":"0","props":{"opacity":"0","bg":"#000"}},{"offset":"1","props":{"opacity":"1","bg":"#fff"}}]`
	got := buildKeyframesCSS(jsonText, "gx-kf-test")
	want := "@keyframes gx-kf-test {0%{opacity:0;background-color:#000;}100%{opacity:1;background-color:#fff;}}"
	// map 遍历顺序不定，改为逐片段断言。
	if !strings.HasPrefix(got, "@keyframes gx-kf-test {") {
		t.Errorf("缺少 keyframes 头: %s", got)
	}
	for _, frag := range []string{"0%{", "100%{", "opacity:0;", "opacity:1;", "background-color:#000;", "background-color:#fff;"} {
		if !strings.Contains(got, frag) {
			t.Errorf("缺少片段 %q: %s", frag, got)
		}
	}
	_ = want
}

func TestBuildKeyframesCSSOffsetForms(t *testing.T) {
	// offset 支持小数与百分号。
	got := buildKeyframesCSS(`[{"offset":0.5,"props":{"opacity":"0.5"}},{"offset":"75%","props":{"opacity":"1"}}]`, "gx-kf-x")
	for _, frag := range []string{"50%{", "75%{", "opacity:0.5;", "opacity:1;"} {
		if !strings.Contains(got, frag) {
			t.Errorf("缺少 %q: %s", frag, got)
		}
	}
}

func TestBuildKeyframesCSSInvalid(t *testing.T) {
	if buildKeyframesCSS("", "x") != "" {
		t.Error("空 JSON 应返回空串")
	}
	if buildKeyframesCSS("not json", "x") != "" {
		t.Error("非法 JSON 应返回空串")
	}
	if buildKeyframesCSS(`[]`, "x") != "" {
		t.Error("空数组应返回空串")
	}
	// 无可用属性时返回空（keyframePropName 白名单过滤）。
	if buildKeyframesCSS(`[{"offset":"0","props":{"bogus":"x"}}]`, "x") != "" {
		t.Error("无可用属性应返回空串")
	}
}

func TestAnimationCSSWithKeyframes(t *testing.T) {
	// 自定义动画简写串无 name（"1000ms -1"），用 hash 帧名产出 CSS。
	got := animationCSSWithKeyframes("1000ms -1", "gx-kf-test")
	if got != "gx-kf-test 1s linear infinite" {
		t.Errorf("自定义动画 CSS = %q", got)
	}
	// 有限次数。
	got = animationCSSWithKeyframes("500ms 3", "gx-kf-test")
	if got != "gx-kf-test 0.5s linear 3" {
		t.Errorf("有限次数 CSS = %q", got)
	}
	// 秒单位。
	got = animationCSSWithKeyframes("1.06s infinite", "gx-kf-test")
	if got != "gx-kf-test 1.06s linear infinite" {
		t.Errorf("秒单位 CSS = %q", got)
	}
	// kfName 空时走原 blink 路径（回归）。
	if got := animationCSSWithKeyframes("blink 1.06s infinite", ""); got != "gx-blink 1.06s steps(1) infinite" {
		t.Errorf("内置 blink 路径被破坏: %q", got)
	}
}

func TestAnimationDurationFallback(t *testing.T) {
	cases := []struct {
		in   string
		want int64
	}{
		{"1000ms -1", 1000},
		{"1.06s infinite", 1060},
		{"500ms 3", 500},
		{"infinite", 0},
	}
	for _, c := range cases {
		if got := animationDurationFallback(c.in); got != c.want {
			t.Errorf("animationDurationFallback(%q)=%d, want %d", c.in, got, c.want)
		}
	}
}

// ===== 跨层契约：fixture 为 gox-core Style.Props() 真实产出 =====

const goxcoreKeyframesFixture = `[{"offset":"0","props":{"bg":"#000000","opacity":"0","transform":"translateX(-100px)"}},{"offset":"0.5","props":{"opacity":"0.5"}},{"offset":"1","props":{"bg":"#ffffff","opacity":"1","transform":"translateX(0px)"}}]`

func TestContractGoxcoreFixtureKeyframesCSS(t *testing.T) {
	got := buildKeyframesCSS(goxcoreKeyframesFixture, "gx-kf-contract")
	// 三帧、属性映射（bg→background-color）、offset→百分比。
	for _, frag := range []string{
		"@keyframes gx-kf-contract {",
		"0%{", "50%{", "100%{",
		"opacity:0;", "opacity:0.5;", "opacity:1;",
		"background-color:#000000;", "background-color:#ffffff;",
		"transform:translateX(-100px);", "transform:translateX(0px);",
	} {
		if !strings.Contains(got, frag) {
			t.Errorf("真实 fixture 缺少片段 %q\n产出: %s", frag, got)
		}
	}
}

func TestContractNoNameShorthandDurationIterations(t *testing.T) {
	// gox-core 无 name 自定义动画："2000ms 3" → 时长 2s、3 次。
	got := animationCSSWithKeyframes("2000ms 3", "gx-kf-contract")
	if got != "gx-kf-contract 2s linear 3" {
		t.Errorf("无 name 有限次数 = %q", got)
	}
	got = animationCSSWithKeyframes("1.5s infinite", "gx-kf-contract")
	if got != "gx-kf-contract 1.5s linear infinite" {
		t.Errorf("无 name infinite = %q", got)
	}
}

func TestContractOutOfOrderOffsetsCSS(t *testing.T) {
	// CSS @keyframes 声明顺序无关，浏览器按 offset 排序；此处只需保证全部产出。
	raw := `[{"offset":"1","props":{"opacity":"1"}},{"offset":"0","props":{"opacity":"0"}},{"offset":"0.5","props":{"opacity":"0.5"}}]`
	got := buildKeyframesCSS(raw, "gx-kf-order")
	for _, frag := range []string{"0%{", "50%{", "100%{", "opacity:0;", "opacity:0.5;", "opacity:1;"} {
		if !strings.Contains(got, frag) {
			t.Errorf("乱序帧缺少 %q: %s", frag, got)
		}
	}
}

func TestBackgroundImagePropertiesPassthrough(t *testing.T) {
	// 4 个背景图属性必须被识别为内联样式键，否则会走 setAttribute 失效。
	for _, k := range []string{"background-image", "background-size", "background-position", "background-repeat"} {
		if !isStyleKey(k) {
			t.Errorf("%q 应被识别为样式键", k)
		}
	}
	// 属性名本身就是合法 CSS 名，cssName 应原样返回。
	if got := cssName("background-image"); got != "background-image" {
		t.Errorf("cssName(background-image)=%q", got)
	}
	// background-image：url()/渐变/none 原样透传；裸 data URI/路径包 url(...)
	// （GX 三端约定允许裸 src，但浏览器 CSS 只认 url()，不包则静默失效）。
	// 其余背景属性原样透传，不应被加 px。
	for _, tc := range []struct{ key, value, want string }{
		{"background-image", "url(a.png)", "url(a.png)"},
		{"background-image", "url(\"data:image/png;base64,AAA\")", "url(\"data:image/png;base64,AAA\")"},
		{"background-image", "none", "none"},
		{"background-image", "linear-gradient(90deg,#f00,#00f)", "linear-gradient(90deg,#f00,#00f)"},
		{"background-image", "data:image/png;base64,AAA", "url(\"data:image/png;base64,AAA\")"},
		{"background-image", "img/bg.png", "url(\"img/bg.png\")"},
		{"background-size", "cover", "cover"},
		{"background-size", "50% 25%", "50% 25%"},
		{"background-position", "center", "center"},
		{"background-position", "0% 0%", "0% 0%"},
		{"background-repeat", "no-repeat", "no-repeat"},
	} {
		if got := cssValue(tc.key, tc.value); got != tc.want {
			t.Errorf("cssValue(%q,%q)=%q want %q", tc.key, tc.value, got, tc.want)
		}
	}
}

// TestRNShadowCSS：RN 拆分阴影合成 box-shadow（Web 浏览器不认拆分属性）。
// 五值任意顺序到达都应合成同一结果；opacity 0.5 → alpha≈128；无 offset/radius → 空。
func TestRNShadowCSS(t *testing.T) {
	got := rnShadowCSS("gray", "1.5", "1", "0.5", "2")
	if got == "" || !strings.Contains(got, "rgba(") {
		t.Fatalf("应合成 box-shadow 多层 rgba, got %q", got)
	}
	// 24 层展开（与 Skia/Rust 一致）
	if layers := strings.Count(got, "rgba("); layers != 24 {
		t.Errorf("应展开 24 层, got %d: %q", layers, got)
	}
	// 命名色 gray → rgb(128,128,128)，opacity 0.5 → baseA=128（非默认 90）
	if !strings.Contains(got, "rgba(128,128,128,") {
		t.Errorf("shadowColor:gray + opacity:0.5 应得 rgba(128,128,128,..), got %q", got)
	}
	// 无任何 offset/radius → 无阴影
	if got := rnShadowCSS("gray", "", "", "", ""); got != "" {
		t.Errorf("无 offset/radius 应返回空, got %q", got)
	}
	// 仅 radius（RN 常见 shadowRadius 单独）也应合成
	if got := rnShadowCSS("", "", "", "", "3"); got == "" {
		t.Error("仅 shadow-radius 也应合成阴影")
	}
}

// TestRNShadowSetAttr：mem 驱动逐属性到达（乱序）后合成 box-shadow 写入 styles。
func TestRNShadowSetAttr(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	id := d.Create("div", scene.NodeID(1))
	// 乱序到达：radius → color → opacity → offset-y → offset-x
	d.SetAttr(id, "shadow-radius", "2")
	d.SetAttr(id, "shadow-color", "gray")
	d.SetAttr(id, "shadow-opacity", "0.5")
	d.SetAttr(id, "shadow-offset-y", "1")
	d.SetAttr(id, "shadow-offset-x", "1.5")
	css, ok := d.elements[id].styles["box-shadow"]
	if !ok || !strings.Contains(css, "rgba(") {
		t.Errorf("合成 box-shadow 应写入 styles, got %q", css)
	}
}

// TestRNShadowExplicitPriority：显式 box-shadow 到达后，拆分属性不应覆盖。
// TestPaddingEdgeSidesStyleKeys：逐边 padding 与 RN 水平/垂直简写必须被识别为
// 内联样式键。Shop-React-Native FoodInfo.js 用 paddingHorizontal/paddingVertical，
// 拆成 kebab 后是 padding-horizontal/vertical；另有 padding-left/right/top/bottom
// 逐边写法。缺白名单会让这些键被静默丢弃 → Web 端内边距为 0（三端不一致）。
func TestPaddingEdgeSidesStyleKeys(t *testing.T) {
	for _, k := range []string{
		"padding-left", "padding-right", "padding-top", "padding-bottom",
		"padding-horizontal", "padding-vertical",
	} {
		if !isStyleKey(k) {
			t.Errorf("isStyleKey(%q) 应为 true（逐边/RN 简写 padding 必须透传）", k)
		}
	}
}

// TestRNPaddingShorthandSetAttr：RN padding-horizontal/vertical 经 mem 驱动
// 展开成浏览器认识的逐边 CSS 键（padding-left/right、padding-top/bottom）。
func TestRNPaddingShorthandSetAttr(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	id := d.Create("div", scene.NodeID(1))
	d.SetAttr(id, "padding-horizontal", "20")
	d.SetAttr(id, "padding-vertical", "10")
	st := d.elements[id].styles
	for k, want := range map[string]string{
		"padding-left": "20", "padding-right": "20",
		"padding-top": "10", "padding-bottom": "10",
	} {
		if got := st[k]; got != want {
			t.Errorf("styles[%q] = %q, want %q", k, got, want)
		}
	}
	// 清空简写应同步删掉两条逐边。
	d.SetAttr(id, "padding-horizontal", "")
	if _, ok := d.elements[id].styles["padding-left"]; ok {
		t.Error("清空 padding-horizontal 应删除 padding-left")
	}
}

func TestRNShadowExplicitPriority(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	id := d.Create("div", scene.NodeID(1))
	d.SetAttr(id, "shadow-color", "gray")
	d.SetAttr(id, "shadow-offset-x", "1.5")
	d.SetAttr(id, "box-shadow", "0 2px 4px 0 rgba(0,0,0,0.3)")
	before := d.elements[id].styles["box-shadow"]
	d.SetAttr(id, "shadow-offset-y", "9") // 显式 box-shadow 之后的拆分应被忽略
	after := d.elements[id].styles["box-shadow"]
	if before != after {
		t.Errorf("显式 box-shadow 应优先, before=%q after=%q", before, after)
	}
}

// TestBorderEdgeAndCornerStyleKeys 守护 8 个单边边框 + 4 个四角圆角 prop 的 Web 透传：
// 这些 key 是合法 CSS 属性名，cssName 原样返回、cssValue 数值加 px。
func TestBorderEdgeAndCornerStyleKeys(t *testing.T) {
	for _, k := range []string{
		"border-top-width", "border-right-width", "border-bottom-width", "border-left-width",
		"border-top-color", "border-right-color", "border-bottom-color", "border-left-color",
		"border-top-left-radius", "border-top-right-radius",
		"border-bottom-left-radius", "border-bottom-right-radius",
	} {
		if !isStyleKey(k) {
			t.Errorf("isStyleKey(%q) 应为 true（单边边框/四角圆角必须透传给 CSS）", k)
		}
		if got := cssName(k); got != k {
			t.Errorf("cssName(%q)=%q，逐角圆角/边框应原样透传", k, got)
		}
	}
	// 四角圆角数值加 px；颜色与 align 类不改。
	if got := cssValue("border-top-left-radius", "8"); got != "8px" {
		t.Errorf("border-top-left-radius=8 应转 8px，得到 %q", got)
	}
	if got := cssValue("border-bottom-right-radius", "50%"); got != "50%" {
		t.Errorf("百分比圆角应原样透传，得到 %q", got)
	}
}

// TestFlexDecorationStyleKeys 守护 flex/flex-basis/text-decoration(-line) 的 Web 透传：
// flex:1 必须保持无量纲（不能变 1px），flex-basis 数值加 px；删除线原样透传。
func TestFlexDecorationStyleKeys(t *testing.T) {
	for _, k := range []string{"flex", "flex-basis", "text-decoration", "text-decoration-line"} {
		if !isStyleKey(k) {
			t.Errorf("isStyleKey(%q) 应为 true", k)
		}
	}
	if got := cssValue("flex", "1"); got != "1" {
		t.Errorf("flex:1 应无量纲，得到 %q", got)
	}
	if got := cssValue("flex", "1 1 0"); got != "1 1 0" {
		t.Errorf("flex 多值应原样透传，得到 %q", got)
	}
	if got := cssValue("flex-basis", "100"); got != "100px" {
		t.Errorf("flex-basis:100 应为 100px，得到 %q", got)
	}
	if got := cssValue("text-decoration", "line-through"); got != "line-through" {
		t.Errorf("text-decoration 应原样透传，得到 %q", got)
	}
	// flex/flex-basis 表达子项伸缩，但不需要给自己补 display:flex（容器由 flex-direction 等触发）。
	if isFlexLayoutKey("flex") || isFlexLayoutKey("flex-basis") {
		t.Error("flex/flex-basis 不应触发容器 display:flex 补全")
	}
}
