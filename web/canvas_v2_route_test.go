package web

import (
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
	"github.com/robertpanvip/gox-core/runtime/canvas"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	"github.com/robertpanvip/gox-core/runtime/signal"
)

// 构造两个 canvas 节点：
//   - id=live：命令式，同时写 v1 ops + v2 cmds（应走 v2）
//   - id=icon：静态矢量，只写 v1 ops（应留 v1）
func canvasRouteInst() *scene.Instance {
	opsV1 := canvas.Encode([]canvas.Op{{Kind: canvas.OpRect, X: 0, Y: 0, W: 5, H: 5, Fill: "#f00"}})
	cmdsV2 := canvas.EncodeBitmap([]canvas.BitmapCmd{
		canvas.NormalizeCmd(canvas.BitmapCmd{Op: canvas.CmdFillRect, X: 0, Y: 0, W: 5, H: 5, Fill: "#0f0"}),
	})
	return scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "canvas"},
		{Code: scene.OpAttr, Key: "id", Arg: "live"},
		{Code: scene.OpAttr, Key: canvas.PropKey, Arg: opsV1},
		{Code: scene.OpAttr, Key: canvas.BitmapPropKey, Arg: cmdsV2},
		{Code: scene.OpClose},
		{Code: scene.OpElem, Arg: "canvas"},
		{Code: scene.OpAttr, Key: "id", Arg: "icon"},
		{Code: scene.OpAttr, Key: canvas.PropKey, Arg: opsV1},
		{Code: scene.OpClose},
	}, N: 0})
}

func findByID(t *testing.T, d *memDriver, id string) *memElem {
	t.Helper()
	for e := range d.elements {
		if el := d.Element(e); el != nil && el.attrs["id"] == id {
			return el
		}
	}
	t.Fatalf("未找到 id=%s 的元素", id)
	return nil
}

// build 阶段分流：双写节点走 v2、静态节点走 v1。
func TestCanvasRouteBuild(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.DefaultConfig()); err != nil {
		t.Fatal(err)
	}
	if err := w.Draw(canvasRouteInst().Root()); err != nil {
		t.Fatal(err)
	}
	live := findByID(t, d, "live")
	if len(live.canvasCmd) != 1 {
		t.Fatalf("命令式 canvas 应走 v2：canvasCmd=%d", len(live.canvasCmd))
	}
	if len(live.canvas) != 0 {
		t.Fatalf("命令式 canvas 不应走 v1：canvas=%d", len(live.canvas))
	}
	icon := findByID(t, d, "icon")
	if len(icon.canvas) != 1 {
		t.Fatalf("静态矢量应走 v1：canvas=%d", len(icon.canvas))
	}
	if len(icon.canvasCmd) != 0 {
		t.Fatalf("静态矢量不应有 v2：canvasCmd=%d", len(icon.canvasCmd))
	}
}

// 增量阶段分流：命令式 canvas 更新 cmds+ops 双写时，只新增 v2 命令，v1 ops 被忽略。
func TestCanvasRouteIncremental(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	_ = w.Open(app.DefaultConfig())

	opsV1 := canvas.Encode([]canvas.Op{{Kind: canvas.OpRect, X: 0, Y: 0, W: 5, H: 5, Fill: "#f00"}})
	cmdsA := canvas.EncodeBitmap([]canvas.BitmapCmd{
		canvas.NormalizeCmd(canvas.BitmapCmd{Op: canvas.CmdFillRect, X: 0, Y: 0, W: 5, H: 5, Fill: "#0f0"}),
	})
	cmdsB := canvas.EncodeBitmap([]canvas.BitmapCmd{
		canvas.NormalizeCmd(canvas.BitmapCmd{Op: canvas.CmdFillRect, X: 0, Y: 0, W: 5, H: 5, Fill: "#0f0"}),
		canvas.NormalizeCmd(canvas.BitmapCmd{Op: canvas.CmdClearRect, X: 1, Y: 1, W: 2, H: 2}),
	})
	attrOps, attrCmds := signal.New(opsV1), signal.New(cmdsA)
	inst := scene.Render(scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: "canvas"},
		{Code: scene.OpAttr, Key: "id", Arg: "live"},
		{Code: scene.OpDynAttr, Key: canvas.PropKey, Slot: 0},
		{Code: scene.OpDynAttr, Key: canvas.BitmapPropKey, Slot: 1},
		{Code: scene.OpClose},
	}, N: 2}, func() any { return attrOps() }, func() any { return attrCmds() })
	inst.EnableChanges()

	frame := &app.Frame{Root: inst.Root(), Changes: inst.Changes(), Version: 1, FullSync: true}
	if err := w.Present(frame); err != nil {
		t.Fatal(err)
	}
	inst.TakeChanges()
	live := findByID(t, d, "live")
	if len(live.canvasCmd) != 1 || len(live.canvas) != 0 {
		t.Fatalf("首帧应只走 v2：cmds=%d ops=%d", len(live.canvasCmd), len(live.canvas))
	}

	// 第二帧：同时更新两条属性（模拟 core flush 双写）。
	attrCmds(cmdsB)
	attrOps(opsV1 + " ") // 触发 v1 ops 也变更
	inst.Update()
	frame2 := &app.Frame{Root: inst.Root(), Changes: inst.Changes(), Version: 2}
	if err := w.Present(frame2); err != nil {
		t.Fatal(err)
	}
	live = findByID(t, d, "live")
	if len(live.canvasCmd) != 2 {
		t.Fatalf("增量帧应新增 1 条 v2：cmds=%d", len(live.canvasCmd))
	}
	if len(live.canvas) != 0 {
		t.Fatalf("命令式 canvas 的 v1 ops 双写应被忽略：ops=%d", len(live.canvas))
	}
}
