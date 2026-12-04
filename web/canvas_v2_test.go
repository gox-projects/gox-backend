package web

import (
	"reflect"
	"testing"

	"github.com/robertpanvip/gox-core/runtime/canvas"
)

// v2Sink 记录绘制调用序列，供 native 断言 v2 执行语义。
// 与 jsCanvasSink（syscall/js 真绘制）实现同一个 CanvasSink 接口。
type v2Sink struct {
	calls []string
}

func (s *v2Sink) SetTransform(a, b, c, d, e, f float32) {
	s.calls = append(s.calls, "transform")
}
func (s *v2Sink) SetAlpha(a float32) {
	s.calls = append(s.calls, "alpha")
}
func (s *v2Sink) SetComposite(m string) {
	s.calls = append(s.calls, "composite")
}
func (s *v2Sink) ClearRect(x, y, w, h float32) {
	s.calls = append(s.calls, "clearRect")
}
func (s *v2Sink) FillRect(x, y, w, h, radius float32, fill string) {
	s.calls = append(s.calls, "fillRect")
}
func (s *v2Sink) StrokeRect(x, y, w, h, radius float32, stroke string, lw float32) {
	s.calls = append(s.calls, "strokeRect")
}
func (s *v2Sink) FillPath(d, fill string) {
	s.calls = append(s.calls, "fillPath")
}
func (s *v2Sink) StrokePath(d, stroke string, lw float32) {
	s.calls = append(s.calls, "strokePath")
}

func mkCmd(op canvas.CmdKind, m canvas.Matrix, x, y, w, h float32) canvas.BitmapCmd {
	return canvas.NormalizeCmd(canvas.BitmapCmd{Op: op, M: m, X: x, Y: y, W: w, H: h, Fill: "#f00"})
}

// 首次执行：新命令全部绘制（每条 3 条状态调用 + 1 条绘制）。
func TestCanvasV2FirstFrameDrawsAll(t *testing.T) {
	var surf canvasV2Surface
	sink := &v2Sink{}
	cmds := []canvas.BitmapCmd{
		mkCmd(canvas.CmdFillRect, canvas.Identity(), 0, 0, 10, 10),
		mkCmd(canvas.CmdClearRect, canvas.Identity(), 2, 2, 4, 4),
	}
	applyCanvasV2(&surf, cmds, 20, 20, sink)
	want := []string{
		"transform", "alpha", "composite", "fillRect",
		"transform", "alpha", "composite", "clearRect",
	}
	if !reflect.DeepEqual(sink.calls, want) {
		t.Fatalf("calls=%v want=%v", sink.calls, want)
	}
	if surf.cursor != 2 {
		t.Fatalf("cursor=%d want 2", surf.cursor)
	}
}

// 增量：第二帧追加命令，只画新增那条，旧像素不动（无 clearRect 全清）。
func TestCanvasV2IncrementalOnlyDrawsNew(t *testing.T) {
	var surf canvasV2Surface
	sink := &v2Sink{}
	f1 := []canvas.BitmapCmd{mkCmd(canvas.CmdFillRect, canvas.Identity(), 0, 0, 10, 10)}
	applyCanvasV2(&surf, f1, 20, 20, sink)
	sink.calls = nil

	f2 := append(append([]canvas.BitmapCmd{}, f1...),
		mkCmd(canvas.CmdFillRect, canvas.Identity(), 10, 10, 5, 5))
	applyCanvasV2(&surf, f2, 20, 20, sink)
	want := []string{"transform", "alpha", "composite", "fillRect"}
	if !reflect.DeepEqual(sink.calls, want) {
		t.Fatalf("增量帧 calls=%v want=%v（应只画新增 1 条）", sink.calls, want)
	}
}

// 静止帧：命令流不变，零绘制调用（性能契约）。
func TestCanvasV2IdleFrameDrawsNothing(t *testing.T) {
	var surf canvasV2Surface
	sink := &v2Sink{}
	f1 := []canvas.BitmapCmd{mkCmd(canvas.CmdFillRect, canvas.Identity(), 0, 0, 10, 10)}
	applyCanvasV2(&surf, f1, 20, 20, sink)
	sink.calls = nil
	applyCanvasV2(&surf, f1, 20, 20, sink)
	if len(sink.calls) != 0 {
		t.Fatalf("静止帧不应有绘制，got %v", sink.calls)
	}
}

// BUG-1 回归：变换矩阵必须下传给 sink（setTransform），不能丢弃。
func TestCanvasV2TransformPropagates(t *testing.T) {
	var surf canvasV2Surface
	sink := &v2SinkRot{}
	m := canvas.Matrix{A: 0, B: 1, C: -1, D: 0, E: 10, F: 5} // 旋转 90° + 平移
	cmd := canvas.NormalizeCmd(canvas.BitmapCmd{
		Op: canvas.CmdFillRect, M: m, X: 0, Y: 0, W: 5, H: 5, Fill: "#0f0",
	})
	applyCanvasV2(&surf, []canvas.BitmapCmd{cmd}, 20, 20, sink)
	if !sink.gotTransform {
		t.Fatal("变换矩阵未下传（BUG-1：rotate/translate/scale 丢失）")
	}
	if sink.a != m.A || sink.b != m.B || sink.c != m.C || sink.d != m.D || sink.e != m.E || sink.f != m.F {
		t.Fatalf("矩阵不符: got %v,%v,%v,%v,%v,%v", sink.a, sink.b, sink.c, sink.d, sink.e, sink.f)
	}
}

// v2SinkRot 只捕获矩阵参数。
type v2SinkRot struct{ v2Sink; gotTransform bool; a, b, c, d, e, f float32 }

func (s *v2SinkRot) SetTransform(a, b, c, d, e, f float32) {
	s.gotTransform = true
	s.a, s.b, s.c, s.d, s.e, s.f = a, b, c, d, e, f
}

// 尺寸变化：重置画布（先全清）并从头重放全部命令。
func TestCanvasV2ResizeResets(t *testing.T) {
	var surf canvasV2Surface
	sink := &v2Sink{}
	f1 := []canvas.BitmapCmd{mkCmd(canvas.CmdFillRect, canvas.Identity(), 0, 0, 10, 10)}
	applyCanvasV2(&surf, f1, 20, 20, sink)
	sink.calls = nil
	applyCanvasV2(&surf, f1, 40, 40, sink) // 尺寸变化
	if sink.calls[0] != "clearRect" {
		t.Fatalf("尺寸变化应先全清再重放, calls=%v", sink.calls)
	}
	// 全清(1) + 重放1条(4：transform/alpha/composite/fillRect)
	if len(sink.calls) != 5 {
		t.Fatalf("重置后应全清+重放全部, calls=%v", sink.calls)
	}
}

// 命令流缩短（画布被重建）：从头重放。
func TestCanvasV2StreamShrinkResets(t *testing.T) {
	var surf canvasV2Surface
	sink := &v2Sink{}
	f2 := []canvas.BitmapCmd{
		mkCmd(canvas.CmdFillRect, canvas.Identity(), 0, 0, 10, 10),
		mkCmd(canvas.CmdFillRect, canvas.Identity(), 10, 10, 5, 5),
	}
	applyCanvasV2(&surf, f2, 20, 20, sink)
	sink.calls = nil
	applyCanvasV2(&surf, f2[:1], 20, 20, sink) // 命令流缩短
	if sink.calls[0] != "clearRect" {
		t.Fatalf("流缩短应先全清, calls=%v", sink.calls)
	}
	if len(sink.calls) != 5 {
		t.Fatalf("流缩短应全清+重放剩余全部, calls=%v", sink.calls)
	}
}

// path fill/stroke + 圆角矩形 + alpha/composite。
func TestCanvasV2PathAndStyle(t *testing.T) {
	var surf canvasV2Surface
	sink := &v2Sink{}
	cmds := []canvas.BitmapCmd{
		canvas.NormalizeCmd(canvas.BitmapCmd{Op: canvas.CmdFill, D: "M0 0 L5 5 Z", Fill: "#00f", Alpha: 0.5}),
		canvas.NormalizeCmd(canvas.BitmapCmd{Op: canvas.CmdStroke, D: "M0 0 L5 5", Stroke: "#0f0", LineWidth: 2, Composite: "multiply"}),
	}
	applyCanvasV2(&surf, cmds, 20, 20, sink)
	want := []string{
		"transform", "alpha", "composite", "fillPath",
		"transform", "alpha", "composite", "strokePath",
	}
	if !reflect.DeepEqual(sink.calls, want) {
		t.Fatalf("calls=%v want=%v", sink.calls, want)
	}
}
