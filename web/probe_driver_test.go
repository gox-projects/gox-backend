//go:build !js || !wasm

package gxweb

// probe_driver_test.go：验证 Web（native memDriver）探针跑通 P0 树/布局 + P1 事件/断言。

import (
	"testing"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

func webProbeTree(log *[]string) *gxscene.Node {
	root := &gxscene.Node{Type: gxscene.NodeDiv, Kind: "div", Props: map[string]any{
		"gx-name": "root", "width": 360, "height": 240, "bg": "#0f172a",
	}}
	card := &gxscene.Node{Type: gxscene.NodeDiv, Kind: "div", Props: map[string]any{
		"gx-name": "card", "width": 180, "height": 90, "bg": "#f43f5e", "border-radius": 14,
	}}
	card.Handlers = map[string]any{
		"onClick": func(ctx gxscene.EventContext) { *log = append(*log, "click") },
	}
	input := &gxscene.Node{Type: gxscene.NodeDiv, Kind: "input", Props: map[string]any{
		"gx-name": "nameInput", "width": 160, "height": 32,
	}}
	input.Handlers = map[string]any{
		"onInput": func(ctx gxscene.EventContext) { *log = append(*log, "input:"+ctx.Synthetic.Value()) },
	}
	root.Children = []*gxscene.Node{card, input}
	var id gxscene.NodeID = 1
	assignIDsWeb(root, &id)
	return root
}

func assignIDsWeb(n *gxscene.Node, next *gxscene.NodeID) {
	if n.ID == 0 {
		n.ID = *next
		*next++
	}
	for _, c := range n.Children {
		assignIDsWeb(c, next)
	}
}

func TestWebProbeDriverP0(t *testing.T) {
	log := []string{}
	root := webProbeTree(&log)
	p := NewProbeDriver()
	defer p.Close()

	cap := p.Capabilities()
	if cap.Screenshot || !cap.Tree || !cap.Layout {
		t.Fatalf("Web native 能力应 Screenshot=false: %+v", cap)
	}
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}
	snap, err := p.Snapshot(probe.SnapshotOpts{WithTree: true})
	if err != nil {
		t.Fatal(err)
	}
	if len(snap.Tree) == 0 {
		t.Fatal("树为空")
	}
	flat := probe.FlattenTree(snap.Tree)
	var card *probe.TreeNode
	for _, n := range flat {
		if n.Name == "card" {
			card = n
		}
	}
	if card == nil {
		t.Fatalf("card 未找到: %+v", flat)
	}
	if card.Props["bg"] != "#f43f5e" {
		t.Errorf("card bg = %q", card.Props["bg"])
	}
	if r := probe.AssertOne(snap, probe.Assertion{Kind: "attrs", Node: "card", Attr: "border-radius", Value: "14"}); !r.OK {
		t.Fatalf("attrs 断言失败: %s", r.Detail)
	}
	// memDriver 下 Rect 可能无真实布局（native 无 CSS 引擎），仅验证不崩。
	t.Logf("card rect = %+v", card.Rect)
}

func TestWebProbeDriverP1(t *testing.T) {
	log := []string{}
	root := webProbeTree(&log)
	p := NewProbeDriver()
	defer p.Close()
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}
	// input by gx-name
	if err := p.Apply(probe.Action{Kind: "input", NodeID: "nameInput", Value: "Bob"}); err != nil {
		t.Fatalf("input: %v", err)
	}
	found := false
	for _, l := range log {
		if l == "input:Bob" {
			found = true
		}
	}
	if !found {
		t.Fatalf("input 未派发: log=%v", log)
	}
	// click by gx-name
	if err := p.Apply(probe.Action{Kind: "click", NodeID: "card"}); err != nil {
		t.Fatalf("click: %v", err)
	}
}
