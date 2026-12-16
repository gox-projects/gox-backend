package rustbackend

// InputEvent → 统一合成事件转换的契约测试：字段按 scene.EventField* 落位，
// 与 Skia/Web 端口径一致，业务 handler 只读 SyntheticEvent 即可跨后端复用。

import (
	"encoding/json"
	"math"
	"testing"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

func testNode() *scene.Node {
	return scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "div"},
		{Code: scene.OpClose},
	}}).Root().Children[0]
}

func TestInputEventEventContextValue(t *testing.T) {
	ev := InputEvent{Kind: "input", Event: "onInput", Value: "hello"}
	ctx := ev.EventContext(testNode())
	if ctx.Synthetic.Value() != "hello" {
		t.Fatalf("value 未映射: %q", ctx.Synthetic.Value())
	}
	if ctx.Synthetic.Type != scene.EvInput {
		t.Fatalf("事件类型错误: %v", ctx.Synthetic.Type)
	}
}

func TestInputEventEventContextScroll(t *testing.T) {
	ev := InputEvent{Kind: "scroll", Event: "onScroll", ScrollTop: 42, ScrollLeft: 7}
	ctx := ev.EventContext(testNode())
	top, left := ctx.Synthetic.ScrollOffset()
	if top != 42 || left != 7 {
		t.Fatalf("scroll 字段错误: (%v,%v)", top, left)
	}
	if ctx.Synthetic.Type != scene.EvScroll {
		t.Fatalf("事件类型错误: %v", ctx.Synthetic.Type)
	}
	// wheel 也按 scroll 语义映射。
	ev = InputEvent{Kind: "wheel", Event: "onScroll", ScrollTop: 5}
	ctx = ev.EventContext(testNode())
	if top, _ = ctx.Synthetic.ScrollOffset(); top != 5 {
		t.Fatalf("wheel scroll 字段错误: %v", top)
	}
}

func TestInputEventEventContextResize(t *testing.T) {
	ev := InputEvent{Kind: "resize", Event: "onResize", Width: 800, Height: 600}
	ctx := ev.EventContext(testNode())
	w, h := ctx.Synthetic.ViewSize()
	if w != 800 || h != 600 {
		t.Fatalf("resize 尺寸错误: (%v,%v)", w, h)
	}
	if ctx.Synthetic.Type != scene.EvResize {
		t.Fatalf("事件类型错误: %v", ctx.Synthetic.Type)
	}
}

func TestInputEventEventContextFallbackName(t *testing.T) {
	// event 为空时按 kind 兜底 onClick。
	ev := InputEvent{Kind: "click"}
	ctx := ev.EventContext(testNode())
	if ctx.Synthetic.NativeName != "onClick" || ctx.Synthetic.Type != scene.EvClick {
		t.Fatalf("兜底事件名错误: native=%q type=%v", ctx.Synthetic.NativeName, ctx.Synthetic.Type)
	}
}

func TestInputEventV2Fields(t *testing.T) {
	// wheel
	ev := InputEvent{Kind: "wheel", Event: "onWheel", DeltaX: 10, DeltaY: -20, DeltaMode: 1}
	se := ev.EventContext(testNode()).Synthetic
	if dx, dy, mode := se.WheelDelta(); dx != 10 || dy != -20 || mode != 1 {
		t.Fatalf("wheel 字段错误: (%v,%v,%d)", dx, dy, mode)
	}
	// keyboard
	ev = InputEvent{Kind: "key", Event: "onKeyDown", Text: "a", Code: "KeyA", Repeat: true}
	se = ev.EventContext(testNode()).Synthetic
	if se.Key != "a" || se.KeyCode() != "KeyA" || !se.IsRepeat() {
		t.Fatalf("keyboard 字段错误: key=%q code=%q repeat=%v", se.Key, se.KeyCode(), se.IsRepeat())
	}
	// pointer
	ev = InputEvent{Kind: "pointer", Event: "onPointerDown", PointerID: 3, PointerType: "pen", Pressure: 0.7, IsPrimary: true}
	se = ev.EventContext(testNode()).Synthetic
	if id, typ, p, primary := se.PointerInfo(); id != 3 || typ != "pen" || p < 0.699 || p > 0.701 || !primary {
		t.Fatalf("pointer 字段错误: (%d,%q,%v,%v)", id, typ, p, primary)
	}
	// mouse
	ev = InputEvent{Kind: "mouse", Event: "onDblClick", Detail: 2, Buttons: 0, RelatedTarget: "9"}
	se = ev.EventContext(testNode()).Synthetic
	if detail, _ := se.MouseInfo(); detail != 2 || se.RelatedTarget() != "9" {
		t.Fatalf("mouse 字段错误: detail=%d related=%q", detail, se.RelatedTarget())
	}
	// beforeInput
	ev = InputEvent{Kind: "input", Event: "onBeforeInput", InputType: "insertText", Data: "x", Value: "abc"}
	se = ev.EventContext(testNode()).Synthetic
	if se.InputType() != "insertText" || se.InputData() != "x" || se.Value() != "abc" {
		t.Fatalf("beforeInput 字段错误: type=%q data=%q value=%q", se.InputType(), se.InputData(), se.Value())
	}
	// change checked
	ev = InputEvent{Kind: "input", Event: "onChange", Checked: true}
	se = ev.EventContext(testNode()).Synthetic
	if !se.IsChecked() {
		t.Fatal("change checked 未映射")
	}
	// touch（JSON 解析）
	ev = InputEvent{Kind: "touch", Event: "onTouchStart",
		TouchesJSON: `[{"id":1,"x":10,"y":20,"force":0.8,"targetId":"5"}]`,
		ChangedTouchesJSON: `[{"id":1,"x":10,"y":20}]`}
	se = ev.EventContext(testNode()).Synthetic
	touches, changed := se.TouchPoints()
	if len(touches) != 1 || touches[0].Force != 0.8 || touches[0].TargetID != "5" || len(changed) != 1 {
		t.Fatalf("touch 字段错误: (%v,%v)", touches, changed)
	}
}

func TestInputEventFullFields(t *testing.T) {
	// 拖放
	ev := InputEvent{Kind: "drag", Event: "onDrop", DataTransfer: `{"text":"x"}`}
	se := ev.EventContext(testNode()).Synthetic
	if se.DataTransfer() != `{"text":"x"}` {
		t.Errorf("DataTransfer=%q", se.DataTransfer())
	}
	// 动画 / 过渡
	ev = InputEvent{Kind: "animation", Event: "onAnimationEnd", AnimationName: "fade",
		ElapsedTime: 1.5, PseudoElement: "::before"}
	se = ev.EventContext(testNode()).Synthetic
	if n, el, p := se.AnimationInfo(); n != "fade" || math.Abs(el-1.5) > 1e-5 || p != "::before" {
		t.Errorf("AnimationInfo=(%q,%v,%q)", n, el, p)
	}
	ev = InputEvent{Kind: "transition", Event: "onTransitionEnd", PropertyName: "opacity", ElapsedTime: 0.3}
	se = ev.EventContext(testNode()).Synthetic
	if p, el, _ := se.TransitionInfo(); p != "opacity" || math.Abs(el-0.3) > 1e-5 {
		t.Errorf("TransitionInfo=(%q,%v)", p, el)
	}
	// 生命周期
	ev = InputEvent{Kind: "lifecycle", Event: "onVisibilityChange", VisibilityState: "hidden"}
	se = ev.EventContext(testNode()).Synthetic
	if se.VisibilityState() != "hidden" || se.IsPersisted() {
		t.Errorf("Visibility/Persisted=%q %v", se.VisibilityState(), se.IsPersisted())
	}
	ev = InputEvent{Kind: "lifecycle", Event: "onPageShow", Persisted: true}
	se = ev.EventContext(testNode()).Synthetic
	if !se.IsPersisted() {
		t.Errorf("Persisted 未映射")
	}
	// 媒体
	ev = InputEvent{Kind: "media", Event: "onTimeUpdate", CurrentTime: 12, Duration: 100, Volume: 0.7, Muted: true}
	se = ev.EventContext(testNode()).Synthetic
	if c, d, v := se.MediaState(); c != 12 || d != 100 || math.Abs(v-0.7) > 1e-5 || !se.IsMuted() {
		t.Errorf("MediaState=(%v,%v,%v) muted=%v", c, d, v, se.IsMuted())
	}
	// 剪贴板 / 合成输入
	ev = InputEvent{Kind: "clipboard", Event: "onPaste", ClipboardData: "hello"}
	se = ev.EventContext(testNode()).Synthetic
	if se.ClipboardData() != "hello" {
		t.Errorf("ClipboardData=%q", se.ClipboardData())
	}
	ev = InputEvent{Kind: "composition", Event: "onCompositionUpdate", CompositionData: "你好"}
	se = ev.EventContext(testNode()).Synthetic
	if se.CompositionData() != "你好" {
		t.Errorf("CompositionData=%q", se.CompositionData())
	}
}

// TestWireToPublicFullFields 覆盖 Rust→Go 的整条链路：Rust 序列化的 snake_case JSON
// → inputEvent（wire）→ toPublic()（字段拷贝）→ InputEvent.EventContext()（合成事件）。
// 这里刻意用真实 JSON 键名，任何一层漏拷或 json tag 拼错都会在这里暴露。
func TestWireToPublicFullFields(t *testing.T) {
	wireJSON := `{
		"kind":"drag","event":"onDrop","data_transfer":"{\\\"text\\\":\\\"x\\\"}",
		"animation_name":"fade","property_name":"opacity","elapsed_time":1.5,"pseudo_element":"::before",
		"visibility_state":"hidden","persisted":true,
		"current_time":12,"duration":100,"volume":0.7,"muted":true,
		"clipboard_data":"hello","composition_data":"你好"
	}`
	var wire inputEvent
	if err := json.Unmarshal([]byte(wireJSON), &wire); err != nil {
		t.Fatalf("wire 反序列化失败: %v", err)
	}
	pub := wire.toPublic()

	// 先断言 wire→对外拷贝无损（这是 consumeEvents 内联逻辑，之前无测试）。
	if pub.DataTransfer != wire.DataTransfer || pub.AnimationName != wire.AnimationName ||
		pub.PropertyName != wire.PropertyName || pub.ElapsedTime != wire.ElapsedTime ||
		pub.PseudoElement != wire.PseudoElement || pub.VisibilityState != wire.VisibilityState ||
		pub.Persisted != wire.Persisted || pub.CurrentTime != wire.CurrentTime ||
		pub.Duration != wire.Duration || pub.Volume != wire.Volume || pub.Muted != wire.Muted ||
		pub.ClipboardData != wire.ClipboardData || pub.CompositionData != wire.CompositionData {
		t.Fatalf("toPublic 字段拷贝丢失: wire=%+v public=%+v", wire, pub)
	}

	// 再断言对外→合成事件映射正确（端到端）。
	se := pub.EventContext(testNode()).Synthetic
	if se.DataTransfer() != `{\"text\":\"x\"}` {
		t.Errorf("DataTransfer=%q", se.DataTransfer())
	}
	if n, el, p := se.AnimationInfo(); n != "fade" || math.Abs(el-1.5) > 1e-5 || p != "::before" {
		t.Errorf("AnimationInfo=(%q,%v,%q)", n, el, p)
	}
	if pr, el, _ := se.TransitionInfo(); pr != "opacity" || math.Abs(el-1.5) > 1e-5 {
		t.Errorf("TransitionInfo=(%q,%v)", pr, el)
	}
	if se.VisibilityState() != "hidden" || !se.IsPersisted() {
		t.Errorf("Visibility/Persisted=%q %v", se.VisibilityState(), se.IsPersisted())
	}
	if c, d, v := se.MediaState(); c != 12 || d != 100 || math.Abs(v-0.7) > 1e-5 || !se.IsMuted() {
		t.Errorf("MediaState=(%v,%v,%v) muted=%v", c, d, v, se.IsMuted())
	}
	if se.ClipboardData() != "hello" || se.CompositionData() != "你好" {
		t.Errorf("Clipboard/Composition=%q %q", se.ClipboardData(), se.CompositionData())
	}
}

// TestWireCharIndexEndToEnd 覆盖字级命中从 Rust wire 到 EditorCommand 的完整链路。
// 历史 bug：inputEvent(wire) 漏了 char_index 字段 + toPublic 漏拷 → char_index 静默丢失，
// 且 Go int 零值 0 被 core 当成「命中第 0 列」，导致所有点击跳到行首。
// 这里用真实 snake_case JSON 驱动，任何一层断链都会失败。
func TestWireCharIndexToEditorCommand(t *testing.T) {
	cases := []struct {
		name      string
		wire      string
		wantCI    int    // 期望 InputEvent.CharIndex
		wantNID   string // 期望 InputEvent.HitNodeID
		wantOwner string // 期望 InputEvent.HitOwnerID（命中文本所属编辑器行）
		wantProbe bool   // 期望 InputEvent.HitProbe（老 wire 缺字段 → false）
	}{
		{"命中第 5 列", `{"kind":"pointer_down","char_index":5,"hit_node_id":"42","hit_owner_id":"11","hit_probe":true,"x":10,"y":20}`, 5, "42", "11", true},
		{"命中第 0 列（与缺失区分）", `{"kind":"pointer_down","char_index":0,"hit_node_id":"7","hit_owner_id":"3","hit_probe":true}`, 0, "7", "3", true},
		{"未命中 -1（仍做过探测）", `{"kind":"pointer_down","char_index":-1,"hit_probe":true}`, -1, "", "", true},
		{"老后端/字段缺失 → -1 且不探测", `{"kind":"pointer_down"}`, -1, "", "", false},
		{"pointer_move 命中第 7 列", `{"kind":"pointer_move","char_index":7,"hit_node_id":"99","hit_owner_id":"8","hit_probe":true}`, 7, "99", "8", true},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var w inputEvent
			if err := json.Unmarshal([]byte(tc.wire), &w); err != nil {
				t.Fatalf("wire 反序列化失败: %v", err)
			}
			pub := w.toPublic()
			if pub.CharIndex != tc.wantCI {
				t.Fatalf("toPublic CharIndex=%d，期望 %d（wire=%s）", pub.CharIndex, tc.wantCI, tc.wire)
			}
			if pub.HitNodeID != tc.wantNID {
				t.Fatalf("toPublic HitNodeID=%q，期望 %q（wire=%s）", pub.HitNodeID, tc.wantNID, tc.wire)
			}
			if pub.HitOwnerID != tc.wantOwner {
				t.Fatalf("toPublic HitOwnerID=%q，期望 %q（wire=%s）", pub.HitOwnerID, tc.wantOwner, tc.wire)
			}
			if pub.HitProbe != tc.wantProbe {
				t.Fatalf("toPublic HitProbe=%v，期望 %v（wire=%s）", pub.HitProbe, tc.wantProbe, tc.wire)
			}
			// 端到端：pointer 事件经 ToEditorCommand / ToInputHit 后命中字段无损透传。
			if w.Kind == "pointer_down" || w.Kind == "pointer_move" {
				cmd, ok := ToEditorCommand(pub)
				if !ok || cmd.CharIndex != tc.wantCI || cmd.HitOwnerID != tc.wantOwner || cmd.HitProbed != tc.wantProbe {
					t.Fatalf("ToEditorCommand 命中字段丢失: CI=%d owner=%q probe=%v ok=%v", cmd.CharIndex, cmd.HitOwnerID, cmd.HitProbed, ok)
				}
				ih, ok := ToInputHit(pub)
				if !ok || ih.HitProbed != tc.wantProbe {
					t.Fatalf("ToInputHit HitProbed=%v ok=%v，期望 %v", ih.HitProbed, ok, tc.wantProbe)
				}
			}
		})
	}
}

// SVG 精确点击：Rust wire 的 snake_case path_id → 公开 PathID → SyntheticEvent["pathId"]。
func TestInputEventSVGPathID(t *testing.T) {
	var w inputEvent
	if err := json.Unmarshal([]byte(`{"kind":"click","node_id":"2","event":"onClick","path_id":"blob-a","x":80,"y":120}`), &w); err != nil {
		t.Fatalf("wire unmarshal: %v", err)
	}
	pub := w.toPublic()
	if pub.PathID != "blob-a" {
		t.Fatalf("PathID 未从 wire 映射: %q", pub.PathID)
	}
	se := pub.EventContext(testNode()).Synthetic
	if got, _ := se.Data["pathId"].(string); got != "blob-a" {
		t.Fatalf("pathId 未写入 SyntheticEvent.Data: %q", got)
	}
	// 无 path_id 时不写该 key，避免污染普通点击事件。
	se2 := (InputEvent{Kind: "click"}).EventContext(testNode()).Synthetic
	if _, ok := se2.Data["pathId"]; ok {
		t.Fatalf("普通 click 不应带 pathId")
	}
}

// 动画/过渡起止是一次性语义事件：必须走可靠队列而非合并槽，
// 否则在高频 pointer_move 流下 Start/End 会被相互覆盖丢失。
func TestAnimationEventsAreReliable(t *testing.T) {
	for _, kind := range []string{"animation", "transition"} {
		if !(inputEvent{Kind: kind}).reliable() {
			t.Errorf("%s 事件必须走可靠队列（reliable=true）", kind)
		}
	}
	// 高频状态事件仍走合并槽（回归守卫）。
	if (inputEvent{Kind: "pointer_move"}).reliable() {
		t.Error("pointer_move 仍应走合并槽")
	}
}

// TestWireHitInputContainerToInputHit 验证「Input 容器命中」字段从 wire 到 core 命令的
// 端到端透传：点击文字尾部空白时字级命中失败（hit_node_id 空、char_index -1），
// 但 hit_input_id/hit_input_x 必须无损到达 InputHitCommand，core 才能走几何列定位。
func TestWireHitInputContainerToInputHit(t *testing.T) {
	cases := []struct {
		name       string
		wire       string
		wantID     string
		wantX      float64
	}{
		{"尾部空白容器命中", `{"kind":"pointer_down","char_index":-1,"hit_probe":true,"hit_input_id":"9","hit_input_x":123.5}`, "9", 123.5},
		{"拖拽容器命中", `{"kind":"pointer_move","char_index":-1,"hit_probe":true,"hit_input_id":"12","hit_input_x":88}`, "12", 88},
		{"命中字形时容器也在（字级优先）", `{"kind":"pointer_down","char_index":3,"hit_node_id":"42","hit_probe":true,"hit_input_id":"9","hit_input_x":30.5}`, "9", 30.5},
		{"未命中容器（Rust 显式 -1）", `{"kind":"pointer_down","char_index":-1,"hit_probe":true,"hit_input_x":-1}`, "", -1},
		{"老 wire 缺字段（Go 零值 0）", `{"kind":"pointer_down","char_index":-1}`, "", 0},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			var w inputEvent
			if err := json.Unmarshal([]byte(tc.wire), &w); err != nil {
				t.Fatalf("wire 反序列化失败: %v", err)
			}
			pub := w.toPublic()
			if pub.HitInputID != tc.wantID {
				t.Fatalf("toPublic HitInputID=%q，期望 %q", pub.HitInputID, tc.wantID)
			}
			if pub.HitInputX != tc.wantX {
				t.Fatalf("toPublic HitInputX=%v，期望 %v", pub.HitInputX, tc.wantX)
			}
			ih, ok := ToInputHit(pub)
			if !ok {
				t.Fatal("pointer 事件应转成 InputHitCommand")
			}
			if ih.HitInputID != tc.wantID || ih.HitInputX != tc.wantX {
				t.Fatalf("ToInputHit 容器命中字段丢失: id=%q x=%v，期望 %q/%v",
					ih.HitInputID, ih.HitInputX, tc.wantID, tc.wantX)
			}
		})
	}
}
