package skia

// probe_driver_test.go：验证 Skia 探针驱动完整跑通 P0（截图/树/布局）+ P1
// （点击/输入/断言/Golden Diff）闭环，不靠外部进程。

import (
	"os"
	"path/filepath"
	"testing"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
)

func probeTestTree(log *[]string) *gxscene.Node {
	btn := elemNode("div", map[string]any{"gx-name": "buyBtn", "width": 120, "height": 44, "bg": "#f43f5e"})
	btn.Handlers = map[string]any{
		"onClick": func(ctx gxscene.EventContext) { *log = append(*log, "click") },
	}
	input := elemNode("input", map[string]any{"gx-name": "nameInput", "width": 160, "height": 32})
	input.Handlers = map[string]any{
		"onInput": func(ctx gxscene.EventContext) { *log = append(*log, "input:"+ctx.Synthetic.Value()) },
	}
	root := elemNode("div", map[string]any{"gx-name": "root", "width": 360, "height": 240, "bg": "#0f172a", "flex-direction": "column"},
		elemNode("span", map[string]any{"font-size": 16, "color": "#e2e8f0"},
			textNode("Checkout", nil),
		),
		btn,
		input,
	)
	// 分配 ID（模拟 host）
	var id gxscene.NodeID = 1
	assignNodeIDs(root, &id)
	return root
}

func assignNodeIDs(n *gxscene.Node, next *gxscene.NodeID) {
	if n.ID == 0 {
		n.ID = *next
		*next++
	}
	for _, c := range n.Children {
		assignNodeIDs(c, next)
	}
}

func TestProbeDriverP0Snapshot(t *testing.T) {
	log := []string{}
	root := probeTestTree(&log)
	p := NewProbeDriver()
	defer p.Close()

	cap := p.Capabilities()
	if !cap.Screenshot || !cap.Tree || !cap.Layout {
		t.Fatalf("Skia 应全能力: %+v", cap)
	}
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}
	pngPath := filepath.Join(t.TempDir(), "shot.png")
	snap, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: pngPath, WithTree: true})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(pngPath); err != nil {
		t.Fatalf("PNG 未生成: %v", err)
	}
	if snap.PNGSha256 == "" || len(snap.PNGSha256) != 64 {
		t.Fatalf("sha256 缺失: %q", snap.PNGSha256)
	}
	if len(snap.Tree) == 0 {
		t.Fatal("节点树为空")
	}
	flat := probe.FlattenTree(snap.Tree)
	var foundBtn, foundLayout bool
	for _, n := range flat {
		if n.Name == "buyBtn" {
			foundBtn = true
			if n.Rect == nil || n.Rect.W != 120 {
				t.Errorf("buyBtn 布局错误: %+v", n.Rect)
			}
			foundLayout = true
		}
	}
	if !foundBtn || !foundLayout {
		t.Fatalf("buyBtn 未出现在树/布局: flat=%+v", flat)
	}
	// text 断言
	if r := probe.AssertOne(snap, probe.Assertion{Kind: "text", Text: "Checkout"}); !r.OK {
		t.Fatalf("text 断言失败: %s", r.Detail)
	}
}

func TestProbeDriverP1InteractAndGolden(t *testing.T) {
	log := []string{}
	root := probeTestTree(&log)
	p := NewProbeDriver()
	defer p.Close()
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}

	// click：命中 buyBtn（布局在 span 下方，y 约 30~74，x 0~120，取中心 60,50）
	if err := p.Apply(probe.Action{Kind: "click", X: 60, Y: 50}); err != nil {
		t.Fatalf("click: %v", err)
	}
	// input：按 gx-name 定位
	if err := p.Apply(probe.Action{Kind: "input", NodeID: "nameInput", Value: "Alice"}); err != nil {
		t.Fatalf("input: %v", err)
	}
	joined := ""
	for _, l := range log {
		joined += l + ","
	}
	if !strContains(joined, "click") || !strContains(joined, "input:Alice") {
		t.Fatalf("事件未派发: log=%v", log)
	}

	// Golden：同一状态两次截图应完全一致（像素 diff + sha）
	dir := t.TempDir()
	base := filepath.Join(dir, "base.png")
	cur := filepath.Join(dir, "cur.png")
	if _, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: base}); err != nil {
		t.Fatal(err)
	}
	if _, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: cur}); err != nil {
		t.Fatal(err)
	}
	d := probe.DiffPixels(base, cur, 0, 5)
	if !d.Equal {
		t.Fatalf("相同状态 Golden diff 应相等: %+v", d)
	}

	// 制造差异：重新 Load 一个视觉不同的场景（bg 改色），Golden diff 应检出。
	root2 := probeTestTree(&log)
	for _, n := range probe.FlattenTree(nil) { _ = n } // noop
	root2.Props["bg"] = "#00ff00"
	var id2 gxscene.NodeID = 1
	assignNodeIDs(root2, &id2)
	if err := p.Load(root2, 360, 240); err != nil {
		t.Fatal(err)
	}
	if _, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: cur}); err != nil {
		t.Fatal(err)
	}
	d2 := probe.DiffPixels(base, cur, 0, 5)
	if d2.Equal || d2.Mismatch == 0 {
		t.Fatalf("不同场景 Golden diff 应检出差异: %+v", d2)
	}
	h1, _ := probe.Sha256File(base)
	h2, _ := probe.Sha256File(cur)
	if h1 == h2 {
		t.Fatal("不同场景截图 sha 应不同")
	}
}

func strContains(s, sub string) bool {
	for i := 0; i+len(sub) <= len(s); i++ {
		if s[i:i+len(sub)] == sub {
			return true
		}
	}
	return false
}

// TestProbeDriverClickChangesUI：点击 handler 直接改场景节点 props（模拟 signal），
// 验证 P1 完整闭环：点击 → UI 变化 → Golden Diff 检出。
func TestProbeDriverClickChangesUI(t *testing.T) {
	var card *gxscene.Node
	log := []string{}
	card = elemNode("div", map[string]any{"gx-name": "card", "width": 120, "height": 44, "bg": "#f43f5e"})
	card.Handlers = map[string]any{
		"onClick": func(ctx gxscene.EventContext) {
			log = append(log, "click")
			card.Props["bg"] = "#10b981" // 状态变化：红→绿
		},
	}
	root := elemNode("div", map[string]any{"width": 360, "height": 240, "bg": "#ffffff"}, card)
	var id gxscene.NodeID = 1
	assignNodeIDs(root, &id)

	p := NewProbeDriver()
	defer p.Close()
	if err := p.Load(root, 360, 240); err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	base, cur := filepath.Join(dir, "base.png"), filepath.Join(dir, "cur.png")
	if _, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: base}); err != nil {
		t.Fatal(err)
	}
	// 点击卡片中心 (60,22)
	if err := p.Apply(probe.Action{Kind: "click", X: 60, Y: 22}); err != nil {
		t.Fatalf("click: %v", err)
	}
	if len(log) != 1 || card.Props["bg"] != "#10b981" {
		t.Fatalf("点击未改变状态: log=%v bg=%v", log, card.Props["bg"])
	}
	if _, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: cur}); err != nil {
		t.Fatal(err)
	}
	d := probe.DiffPixels(base, cur, 0, 5)
	if d.Equal || d.Mismatch == 0 {
		t.Fatalf("点击前后 Golden Diff 应检出颜色变化: %+v", d)
	}
	t.Logf("点击导致 %d 像素变化，比例 %.4f", d.Mismatch, d.Ratio)
}
