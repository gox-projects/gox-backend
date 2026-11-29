package gxweb

// 核心交互事件的字段映射回归：memDriver 路径验证 FiredEvent → SyntheticEvent 字段写入，
// 并验证多词事件用小写 DOM 名（mouseenter）注册，浏览器才能真实触发。

import (
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

// fireEvent 构造一个带单一 handler 的节点，Draw 后用 domName 触发，handler 内断言字段。
func fireEvent(t *testing.T, handlerKey, domName string, fe FiredEvent, check func(gxscene.EventContext)) {
	t.Helper()
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(gxapp.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	root := mkDiv(1)
	target := mkDiv(2)
	target.Handlers = map[string]any{handlerKey: func(ctx gxscene.EventContext) {
		if ctx.Synthetic == nil {
			t.Errorf("%s: Synthetic 为 nil", handlerKey)
			return
		}
		check(ctx)
	}}
	root.Children = []*gxscene.Node{target}
	if err := w.Draw(root); err != nil {
		t.Fatal(err)
	}
	// 用小写 DOM 名触发，验证注册时用的是 DOMEventName 而非驼峰。
	fe.Name = domName
	fired := false
	for e, m := range w.elems {
		if m.id == target.ID {
			fired = d.Fire(e, fe)
			break
		}
	}
	if !fired {
		t.Fatalf("%s: 用 DOM 名 %q 未触发 handler（可能注册成了驼峰名）", handlerKey, domName)
	}
}

func TestWheelEventFields(t *testing.T) {
	fireEvent(t, "onWheel", "wheel", FiredEvent{DeltaX: 10, DeltaY: -20, DeltaMode: 1},
		func(ctx gxscene.EventContext) {
			dx, dy, mode := ctx.Synthetic.WheelDelta()
			if dx != 10 || dy != -20 || mode != 1 {
				t.Errorf("WheelDelta=(%v,%v,%d) want (10,-20,1)", dx, dy, mode)
			}
		})
}

func TestKeyboardEventFields(t *testing.T) {
	fireEvent(t, "onKeyDown", "keydown", FiredEvent{Key: "a", Code: "KeyA", Repeat: true},
		func(ctx gxscene.EventContext) {
			if ctx.Synthetic.KeyCode() != "KeyA" || !ctx.Synthetic.IsRepeat() || ctx.Synthetic.Key != "a" {
				t.Errorf("keyboard 字段错误: code=%q repeat=%v key=%q",
					ctx.Synthetic.KeyCode(), ctx.Synthetic.IsRepeat(), ctx.Synthetic.Key)
			}
		})
}

func TestPointerEventFields(t *testing.T) {
	fireEvent(t, "onPointerDown", "pointerdown", FiredEvent{
		PointerID: 3, PointerType: "pen", Pressure: 0.7, IsPrimary: true, Buttons: 1,
	}, func(ctx gxscene.EventContext) {
		id, typ, p, primary := ctx.Synthetic.PointerInfo()
		if id != 3 || typ != "pen" || p != 0.7 || !primary {
			t.Errorf("PointerInfo=(%d,%q,%v,%v)", id, typ, p, primary)
		}
	})
}

func TestMouseOverRegisteredLowerCase(t *testing.T) {
	// 多词事件：驼峰 onMouseEnter 必须以 mouseenter 注册，否则浏览器不会触发。
	fireEvent(t, "onMouseEnter", "mouseenter", FiredEvent{X: 5, Y: 6, RelatedTarget: "9"},
		func(ctx gxscene.EventContext) {
			if ctx.Synthetic.X != 5 || ctx.Synthetic.Y != 6 || ctx.Synthetic.RelatedTarget() != "9" {
				t.Errorf("mouseenter 字段错误")
			}
		})
}

func TestTouchEventFields(t *testing.T) {
	touches := []gxscene.TouchPoint{{ID: 1, X: 10, Y: 20, Force: 0.8, TargetID: "5"}}
	fireEvent(t, "onTouchStart", "touchstart", FiredEvent{Touches: touches, ChangedTouches: touches},
		func(ctx gxscene.EventContext) {
			gotT, gotC := ctx.Synthetic.TouchPoints()
			if len(gotT) != 1 || gotT[0].Force != 0.8 || len(gotC) != 1 {
				t.Errorf("TouchPoints=(%v,%v)", gotT, gotC)
			}
		})
}

func TestInputAndChangeFields(t *testing.T) {
	fireEvent(t, "onBeforeInput", "beforeinput", FiredEvent{InputType: "insertText", Data: "x", Value: "abc"},
		func(ctx gxscene.EventContext) {
			if ctx.Synthetic.InputType() != "insertText" || ctx.Synthetic.InputData() != "x" || ctx.Synthetic.Value() != "abc" {
				t.Errorf("input 字段错误: type=%q data=%q value=%q",
					ctx.Synthetic.InputType(), ctx.Synthetic.InputData(), ctx.Synthetic.Value())
			}
		})
	fireEvent(t, "onChange", "change", FiredEvent{Checked: true, Value: "on"},
		func(ctx gxscene.EventContext) {
			if !ctx.Synthetic.IsChecked() || ctx.Synthetic.Value() != "on" {
				t.Errorf("change 字段错误: checked=%v value=%q", ctx.Synthetic.IsChecked(), ctx.Synthetic.Value())
			}
		})
}

func TestFullEventFields(t *testing.T) {
	// 拖放
	fireEvent(t, "onDrop", "drop", FiredEvent{DataTransfer: `{"text":"x"}`},
		func(ctx gxscene.EventContext) {
			if ctx.Synthetic.DataTransfer() != `{"text":"x"}` {
				t.Errorf("DataTransfer=%q", ctx.Synthetic.DataTransfer())
			}
		})
	// 动画 / 过渡
	fireEvent(t, "onAnimationEnd", "animationend", FiredEvent{
		AnimationName: "fade", ElapsedTime: 1.5, PseudoElement: "::before"},
		func(ctx gxscene.EventContext) {
			if n, el, p := ctx.Synthetic.AnimationInfo(); n != "fade" || el != 1.5 || p != "::before" {
				t.Errorf("AnimationInfo=(%q,%v,%q)", n, el, p)
			}
		})
	fireEvent(t, "onTransitionEnd", "transitionend", FiredEvent{
		PropertyName: "opacity", ElapsedTime: 0.3},
		func(ctx gxscene.EventContext) {
			if p, el, _ := ctx.Synthetic.TransitionInfo(); p != "opacity" || el != 0.3 {
				t.Errorf("TransitionInfo=(%q,%v)", p, el)
			}
		})
	// 媒体
	fireEvent(t, "onTimeUpdate", "timeupdate", FiredEvent{
		CurrentTime: 12, Duration: 100, Volume: 0.7, Muted: true},
		func(ctx gxscene.EventContext) {
			if c, d, v := ctx.Synthetic.MediaState(); c != 12 || d != 100 || v != 0.7 || !ctx.Synthetic.IsMuted() {
				t.Errorf("MediaState=(%v,%v,%v) muted=%v", c, d, v, ctx.Synthetic.IsMuted())
			}
		})
	// 剪贴板
	fireEvent(t, "onPaste", "paste", FiredEvent{ClipboardData: "hello"},
		func(ctx gxscene.EventContext) {
			if ctx.Synthetic.ClipboardData() != "hello" {
				t.Errorf("ClipboardData=%q", ctx.Synthetic.ClipboardData())
			}
		})
	// 合成输入
	fireEvent(t, "onCompositionUpdate", "compositionupdate", FiredEvent{CompositionData: "你好"},
		func(ctx gxscene.EventContext) {
			if ctx.Synthetic.CompositionData() != "你好" {
				t.Errorf("CompositionData=%q", ctx.Synthetic.CompositionData())
			}
		})
}

func TestFullEventLowerCaseRegistration(t *testing.T) {
	// 每个新事件族抽查一个，验证多词事件用全小写 DOM 名注册（否则浏览器监听不到）。
	cases := []struct{ handler, dom string }{
		{"onScrollEnd", "scrollend"},
		{"onDragStart", "dragstart"},
		{"onAnimationStart", "animationstart"},
		{"onTransitionEnd", "transitionend"},
		{"onCompositionStart", "compositionstart"},
		{"onGotPointerCapture", "gotpointercapture"},
		{"onLoadedMetadata", "loadedmetadata"},
		{"onTimeUpdate", "timeupdate"},
		{"onVisibilityChange", "visibilitychange"},
		{"onBeforeUnload", "beforeunload"},
	}
	for _, c := range cases {
		fireEvent(t, c.handler, c.dom, FiredEvent{}, func(ctx gxscene.EventContext) {})
	}
}
