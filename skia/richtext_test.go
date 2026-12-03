package skia

// Skia 富文本（语法高亮）回归：div 上挂 rich-text 时应一次分段绘制，
// 且纯文本子节点被跳过，避免单色文字覆盖正确着色。

import (
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestRichTextOnDivSkipsPlainTextChild(t *testing.T) {
	rt := scene.RichText{
		{Text: "func", Color: "#c586c0"},
		{Text: " ", Color: "#d4d4d4"},
		{Text: "main", Color: "#dcdcaa"},
	}
	inst := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "span"},
		{Code: scene.OpDynAttr, Key: scene.PropRichText, Slot: 0},
		{Code: scene.OpAttr, Key: "font-size", Arg: "13"},
		{Code: scene.OpChildText, Arg: rt.Plain()}, // 纯文本子节点：应被跳过
		{Code: scene.OpClose},
	}, N: 1}, func() any { return rt })
	defer inst.Dispose()

	w := NewWindow()
	if err := w.Open(app.WindowConfig{Width: 200, Height: 40}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatalf("Draw: %v", err)
	}
	log := w.DrawLog()
	if got := log.Find("rich-text", "func main"); got != 1 {
		t.Fatalf("应有 1 条 rich-text 绘制记录, log=%v", log)
	}
	if got := log.Find("text", "func main"); got != 0 {
		t.Fatalf("纯文本子节点应被跳过（否则单色覆盖着色）, got=%d log=%v", got, log)
	}
}

func TestRichTextSelectionDrawsBackground(t *testing.T) {
	// 三端统一 selection：富文本里带 Selected 的段应产出 selection 绘制记录，
	// 前景改用 &::selection 子表的 color；未选中段不产出记录。
	rt := scene.RichText{
		{Text: "ab", Color: "#c586c0"},
		{Text: "cd", Color: "#d4d4d4", Selected: true},
		{Text: "ef", Color: "#ce9178"},
	}
	sel := `{"bg":"#b4d5fe","color":"#ffffff"}`
	inst := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "span"},
		{Code: scene.OpDynAttr, Key: scene.PropRichText, Slot: 0},
		{Code: scene.OpAttr, Key: scene.PropSelection, Arg: sel},
		{Code: scene.OpAttr, Key: "font-size", Arg: "13"},
		{Code: scene.OpChildText, Arg: rt.Plain()},
		{Code: scene.OpClose},
	}, N: 1}, func() any { return rt })
	defer inst.Dispose()

	w := NewWindow()
	if err := w.Open(app.WindowConfig{Width: 200, Height: 40}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatalf("Draw: %v", err)
	}
	log := w.DrawLog()
	if got := log.Find("selection", "cd"); got != 1 {
		t.Fatalf("选中段 cd 应有 1 条 selection 背景记录, got=%d log=%v", got, log)
	}
	// 只有选中段画背景；未选中段不画。
	if got := log.Find("selection", "ab"); got != 0 || log.Find("selection", "ef") != 0 {
		t.Errorf("未选中段不应画选区背景, log=%v", log)
	}
}

func TestRichTextEmptyDoesNotSkipChild(t *testing.T) {
	// 富文本为空时不应跳过文本子节点，否则普通文本行会消失。
	inst := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "span"},
		{Code: scene.OpDynAttr, Key: scene.PropRichText, Slot: 0},
		{Code: scene.OpAttr, Key: "font-size", Arg: "13"},
		{Code: scene.OpChildText, Arg: "plain"},
		{Code: scene.OpClose},
	}, N: 1}, func() any { return scene.RichText{} })
	defer inst.Dispose()

	w := NewWindow()
	if err := w.Open(app.WindowConfig{Width: 200, Height: 40}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatalf("Draw: %v", err)
	}
	if got := w.DrawLog().Find("text", "plain"); got != 1 {
		t.Fatalf("空富文本时纯文本子节点应正常绘制, got=%d log=%v", got, w.DrawLog())
	}
}
