package skia

// offscreen_driver_test.go：验证真实 app 经 gxapp 生命周期在 CPU 离屏下渲染，
// 且 Render Trace / 固定时钟 / 资源状态 / Resize / 虚拟输入闭环全部可用。

import (
	"path/filepath"
	"testing"

	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/probe"
	"github.com/robertpanvip/gox-core/runtime/signal"
)

// realAppBlueprint 构造一个"真实 app"：建树函数返回 *gxscene.Instance，
// 内部读 signal（响应式），模拟桌面 app 的 build 形态（等价于 ui.Playground）。
func realAppBlueprint(t *testing.T) *probe.AppBlueprint {
	t.Helper()
	label := signal.New("Offscreen")
	return &probe.AppBlueprint{
		Name: "offscreen-fixture", Title: "Offscreen Fixture",
		Width: 360, Height: 240, Kind: "gx",
		Build: func() any {
			return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
				{Code: gxscene.OpElem, Arg: "div"},
				{Code: gxscene.OpAttr, Key: "gx-name", Arg: "screen"},
				{Code: gxscene.OpAttr, Key: "width", Arg: "360"},
				{Code: gxscene.OpAttr, Key: "height", Arg: "240"},
				{Code: gxscene.OpAttr, Key: "bg", Arg: "#0f172a"},
				{Code: gxscene.OpAttr, Key: "flex-direction", Arg: "column"},
				{Code: gxscene.OpElem, Arg: "span"},
				{Code: gxscene.OpDynChild, Slot: 0},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpElem, Arg: "div"},
				{Code: gxscene.OpAttr, Key: "gx-name", Arg: "panel"},
				{Code: gxscene.OpAttr, Key: "width", Arg: "120"},
				{Code: gxscene.OpAttr, Key: "height", Arg: "44"},
				{Code: gxscene.OpAttr, Key: "bg", Arg: "#f43f5e"},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpClose},
			}}, func() any { return label() })
		},
	}
}

func TestProbeDriverLoadAppLifecycle(t *testing.T) {
	bp := realAppBlueprint(t)
	p := NewProbeDriver()
	defer p.Close()

	cap := p.Capabilities()
	if !cap.Offscreen || !cap.AppLoading || !cap.Readback || !cap.Headless {
		t.Fatalf("Skia 应声明 Offscreen/AppLoading/Readback/Headless: %+v", cap)
	}
	if len(cap.RenderModes) != 1 || cap.RenderModes[0] != probe.RenderModeCPURaster {
		t.Fatalf("应只声明 cpu-raster，未冒充 GPU: %+v", cap.RenderModes)
	}
	cfg := probe.OffscreenConfig{Mode: probe.RenderModeCPURaster, Width: 360, Height: 240}
	if err := p.LoadApp(bp, cfg); err != nil {
		t.Fatalf("LoadApp: %v", err)
	}

	// 真实 app 已经过 gxapp.Render → 首帧已绘制。
	if p.app == nil || p.off == nil {
		t.Fatal("gxapp 应用会话未建立（未走完整生命周期）")
	}
	if p.w.Frames() < 1 {
		t.Fatalf("首帧未绘制: frames=%d", p.w.Frames())
	}

	// Trace：从真实 DrawLog/Hits 投影。
	tr, err := p.Trace()
	if err != nil {
		t.Fatal(err)
	}
	if tr.Mode != probe.RenderModeCPURaster || len(tr.Frames) == 0 {
		t.Fatalf("Trace 错误: %+v", tr)
	}
	f := tr.Frames[0]
	if f.OpCount == 0 || f.HitCount == 0 {
		t.Fatalf("Trace 应含真实绘制/命中记录: %+v", f)
	}

	// Resources。
	rs, err := p.Resources()
	if err != nil || rs.FramesDrawn < 1 {
		t.Fatalf("Resources 错误: %+v err=%v", rs, err)
	}

	// 截图 + 节点树：真实 app 的 gx-name 应出现在树中。
	snap, err := p.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: filepath.Join(t.TempDir(), "app.png"), WithTree: true})
	if err != nil {
		t.Fatal(err)
	}
	if snap.Trace == nil || snap.Resources == nil || snap.Mode != probe.RenderModeCPURaster {
		t.Fatalf("Snapshot 未携带 Offscreen 观测面: %+v", snap)
	}
	flat := probe.FlattenTree(snap.Tree)
	found := false
	for _, n := range flat {
		if n.Name == "panel" {
			found = true
			if n.Rect == nil || n.Rect.W != 120 {
				t.Errorf("真实 app panel 布局错误: %+v", n.Rect)
			}
		}
	}
	if !found {
		t.Fatalf("真实 app 节点未出现在树: %+v", flat)
	}
}

func TestProbeDriverOffscreenDeterministicAndResize(t *testing.T) {
	bp := realAppBlueprint(t)
	cfg := probe.OffscreenConfig{
		Mode:        probe.RenderModeCPURaster,
		Width:       360, Height: 240,
		Determinism: probe.DeterminismConfig{FixedClockUnixNano: 1700000000123456789},
	}
	dir := t.TempDir()

	// 固定时钟 + 同一 app：两次独立会话截图应一致。
	p1 := NewProbeDriver()
	if err := p1.LoadApp(bp, cfg); err != nil {
		t.Fatal(err)
	}
	a := filepath.Join(dir, "a.png")
	if _, err := p1.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: a}); err != nil {
		t.Fatal(err)
	}
	p1.Close()

	p2 := NewProbeDriver()
	defer p2.Close()
	if err := p2.LoadApp(bp, cfg); err != nil {
		t.Fatal(err)
	}
	b := filepath.Join(dir, "b.png")
	if _, err := p2.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: b}); err != nil {
		t.Fatal(err)
	}
	d := probe.DiffPixels(a, b, 0, 3)
	if !d.Equal {
		t.Fatalf("固定时钟下两次渲染应一致: %+v", d)
	}

	// Resize 走真实 Window.Open 路径，视口更新且仍能绘制。
	if err := p2.Apply(probe.Action{Kind: "resize", W: 480, H: 320}); err != nil {
		t.Fatalf("resize: %v", err)
	}
	if p2.width != 480 || p2.height != 320 {
		t.Fatalf("resize 未更新视口: %dx%d", p2.width, p2.height)
	}
	snap, err := p2.Snapshot(probe.SnapshotOpts{WithTree: true})
	if err != nil {
		t.Fatal(err)
	}
	if snap.Viewport.W != 480 || snap.Viewport.H != 320 {
		t.Fatalf("Snapshot 视口错误: %+v", snap.Viewport)
	}
}

func TestProbeDriverLoadAppRejectsTUI(t *testing.T) {
	p := NewProbeDriver()
	defer p.Close()
	bp := &probe.AppBlueprint{Name: "gox-term", Kind: "tui",
		UnsupportedReason: "bubbletea 终端 TUI，无场景树",
		Build:             func() any { return nil }}
	err := p.LoadApp(bp, probe.OffscreenConfig{})
	if err == nil {
		t.Fatal("TUI 应用应被明确拒绝")
	}
}
