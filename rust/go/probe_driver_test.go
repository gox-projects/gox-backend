package rustbackend

// probe_driver_test.go：验证 Rust 探针驱动跑通 P0 结构观测 + P1 事件一致性闭环。

import (
	"testing"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

func rustProbeTree(log *[]string) *gxscene.Node {
	root := &gxscene.Node{Type: gxscene.NodeDiv, Kind: "div", Props: map[string]any{
		"gx-name": "root", "width": 360, "height": 240, "bg": "#0f172a",
	}}
	card := &gxscene.Node{Type: gxscene.NodeDiv, Kind: "div", Props: map[string]any{
		"gx-name": "card", "width": 180, "height": 90, "bg": "#f43f5e", "border-radius": 14,
		"text-align": "center",
	}}
	card.Handlers = map[string]any{
		"onClick": func(ctx gxscene.EventContext) { *log = append(*log, "click") },
	}
	root.Children = []*gxscene.Node{
		card,
		{Type: gxscene.NodeText, Text: "Checkout", Props: map[string]any{"font-size": 16}},
	}
	var id gxscene.NodeID = 1
	assignIDsRust(root, &id)
	return root
}

func assignIDsRust(n *gxscene.Node, next *gxscene.NodeID) {
	if n.ID == 0 {
		n.ID = *next
		*next++
	}
	for _, c := range n.Children {
		assignIDsRust(c, next)
	}
}

func TestRustProbeDriverLoadAndSnapshot(t *testing.T) {
	log := []string{}
	root := rustProbeTree(&log)
	p := NewProbeDriver()
	defer p.Close()

	cap := p.Capabilities()
	if cap.Screenshot || !cap.Tree || !cap.Layout {
		t.Fatalf("Rust 能力应 Screenshot=false: %+v", cap)
	}
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}
	// Rust mirror 真实接收了 frame，节点数应 > 0
	if p.NodeCount() <= 0 {
		t.Fatalf("Rust mirror 节点数 = %d", p.NodeCount())
	}
	snap, err := p.Snapshot(probe.SnapshotOpts{WithTree: true})
	if err != nil {
		t.Fatal(err)
	}
	if len(snap.Tree) == 0 {
		t.Fatal("树为空")
	}
	if r := probe.AssertOne(snap, probe.Assertion{Kind: "text", Text: "Checkout"}); !r.OK {
		t.Fatalf("text 断言失败: %s", r.Detail)
	}
	if r := probe.AssertOne(snap, probe.Assertion{Kind: "attrs", Node: "card", Attr: "border-radius", Value: "14"}); !r.OK {
		t.Fatalf("attrs 断言失败: %s", r.Detail)
	}
}

func TestRustProbeDriverApply(t *testing.T) {
	log := []string{}
	root := rustProbeTree(&log)
	p := NewProbeDriver()
	defer p.Close()
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}
	if err := p.Apply(probe.Action{Kind: "click", NodeID: "card"}); err != nil {
		t.Fatalf("click: %v", err)
	}
	if len(log) != 1 || log[0] != "click" {
		t.Fatalf("click handler 未触发: log=%v", log)
	}
}

// TestThreeBackendTreeParity：同一份 Scene 在三端产出一致的结构化树
// （gx-name + text + 关键 props）。这验证 probe 协议真正 backend-agnostic。
func TestThreeBackendTreeParity(t *testing.T) {
	// 本包只可测 Rust 侧；三端 cross-parity 由 CLI 层集成测试覆盖。
	// 这里断言 Rust 树的稳定身份键（gx-name/kind/text）。
	log := []string{}
	root := rustProbeTree(&log)
	p := NewProbeDriver()
	defer p.Close()
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}
	snap, _ := p.Snapshot(probe.SnapshotOpts{WithTree: true})
	flat := probe.FlattenTree(snap.Tree)
	names := map[string]bool{}
	for _, n := range flat {
		if n.Name != "" {
			names[n.Name] = true
		}
	}
	for _, want := range []string{"root", "card"} {
		if !names[want] {
			t.Errorf("缺少稳定身份 %q", want)
		}
	}
}
