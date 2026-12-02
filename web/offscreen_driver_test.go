//go:build !js || !wasm

package gxweb

// offscreen_driver_test.go：验证 Web AppDriver 走真实 gxapp 生命周期，
// signal 更新经同步 DOM 镜像可观测，且诚实声明 dom-mirror 能力。

import (
	"strings"
	"testing"

	"github.com/robertpanvip/gox-core/runtime/probe"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	Signal "github.com/robertpanvip/gox-core/runtime/signal"
)

func webAppBlueprint() *probe.AppBlueprint {
	count := Signal.New(0)
	return &probe.AppBlueprint{
		Name: "web-test-counter", Title: "Web 计数器", Width: 400, Height: 300, Kind: "gx",
		Build: func() any {
			return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
				{Code: gxscene.OpElem, Arg: "div"},
				{Code: gxscene.OpAttr, Key: "gx-name", Arg: "root"},
				{Code: gxscene.OpElem, Arg: "span"},
				{Code: gxscene.OpAttr, Key: "data-action", Arg: "inc"},
				{Code: gxscene.OpEvent, Key: "onClick", Slot: 0},
				{Code: gxscene.OpChildText, Arg: "加一"},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpElem, Arg: "span"},
				{Code: gxscene.OpAttr, Key: "gx-name", Arg: "count"},
				{Code: gxscene.OpDynChild, Slot: 1},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpClose},
			}, N: 2},
				func() any { return gxscene.Handler(func(gxscene.EventContext) { count(count() + 1) }) },
				func() any { return "count=" + strconvItoa(count()) },
			)
		},
	}
}

func strconvItoa(n int) string {
	if n == 0 {
		return "0"
	}
	neg := n < 0
	if neg {
		n = -n
	}
	var b [20]byte
	i := len(b)
	for n > 0 {
		i--
		b[i] = byte('0' + n%10)
		n /= 10
	}
	if neg {
		i--
		b[i] = '-'
	}
	return string(b[i:])
}

func treeHasText(tree []*probe.TreeNode, want string) bool {
	for _, n := range probe.FlattenTree(tree) {
		if strings.Contains(n.Text, want) {
			return true
		}
	}
	return false
}

func TestWebAppDriverCapabilities(t *testing.T) {
	c := NewProbeDriver().Capabilities()
	if !c.AppLoading || !c.Offscreen || !c.Headless {
		t.Fatalf("Web 应声明 AppLoading/Offscreen/Headless: %+v", c)
	}
	if c.Screenshot || c.Readback || c.PixelReadback {
		t.Fatalf("Web 无像素，不应声称截图/回读: %+v", c)
	}
	if len(c.RenderModes) != 1 || c.RenderModes[0] != probe.RenderModeDOMMirror {
		t.Fatalf("Web 应仅声明 dom-mirror 模式: %+v", c.RenderModes)
	}
}

func TestWebAppDriverLoadAppAndInteract(t *testing.T) {
	p := NewProbeDriver()
	defer p.Close()
	bp := webAppBlueprint()
	cfg := probe.OffscreenConfig{Mode: probe.RenderModeDOMMirror, Width: 400, Height: 300, App: bp.Name}
	if err := p.LoadApp(bp, cfg); err != nil {
		t.Fatalf("LoadApp: %v", err)
	}
	if err := p.WaitIdle(); err != nil {
		t.Fatalf("WaitIdle: %v", err)
	}
	snap, err := p.Snapshot(probe.SnapshotOpts{WithTree: true})
	if err != nil {
		t.Fatalf("Snapshot: %v", err)
	}
	if snap.Mode != probe.RenderModeDOMMirror {
		t.Fatalf("模式应为 dom-mirror, got %s", snap.Mode)
	}
	if len(snap.Tree) == 0 || !treeHasText(snap.Tree, "count=0") {
		t.Fatalf("首帧应有 count=0 节点树: %+v", snap.Tree)
	}
	if snap.Trace == nil || !snap.Trace.Frames[0].OpsPlaceholder {
		t.Fatal("Trace 应存在且声明 OpsPlaceholder（不伪装真实绘制指令）")
	}
	if snap.Resources == nil || snap.Resources.FramesPresented < 1 {
		t.Fatalf("Resources 应报告真实帧数: %+v", snap.Resources)
	}

	// 通过选择器点击 inc 按钮，触发真实 signal 更新。
	if err := p.Apply(probe.Action{Kind: "click", NodeID: "data-action=inc"}); err != nil {
		t.Fatalf("Apply click: %v", err)
	}
	if err := p.WaitIdle(); err != nil {
		t.Fatalf("WaitIdle after click: %v", err)
	}
	snap, _ = p.Snapshot(probe.SnapshotOpts{WithTree: true})
	if !treeHasText(snap.Tree, "count=1") {
		t.Fatalf("点击后应变为 count=1（signal 更新走通）, tree=%+v", snap.Tree)
	}

	// wait_idle 动作应为空操作（不报错）。
	if err := p.Apply(probe.Action{Kind: "wait_idle"}); err != nil {
		t.Fatalf("wait_idle 应为空操作: %v", err)
	}

	// Resize 走真实窗口路径且不丢状态。
	if err := p.Resize(320, 240); err != nil {
		t.Fatalf("Resize: %v", err)
	}
	snap, _ = p.Snapshot(probe.SnapshotOpts{WithTree: true})
	if snap.Viewport.W != 320 || snap.Viewport.H != 240 {
		t.Fatalf("Resize 后视口应更新: %+v", snap.Viewport)
	}

	// Reload 全量重建不报错。
	if err := p.Reload(); err != nil {
		t.Fatalf("Reload: %v", err)
	}
}

func TestWebAppDriverRejectsWrongMode(t *testing.T) {
	p := NewProbeDriver()
	defer p.Close()
	err := p.LoadApp(webAppBlueprint(), probe.OffscreenConfig{Mode: probe.RenderModeCPURaster})
	if err == nil {
		t.Fatal("Web 应拒绝 cpu-raster（不冒充光栅后端）")
	}
}
