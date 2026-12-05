package web

// Web 后端 video 组件测试（native memDriver 镜像）：
// 验证 HTMLVideoElement 的写方向（play/pause/seek/muted/loop/rate/volume）经
// Driver.VideoControl 下发、读方向（VideoState）回读、事件回投字段映射。

import (
	"strings"
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	gxvideo "github.com/robertpanvip/gox-core/runtime/video"
)

func videoTpl(src string) scene.Template {
	return scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: gxvideo.Kind},
		{Code: scene.OpAttr, Key: gxvideo.PropSrc, Arg: src},
		{Code: scene.OpAttr, Key: gxvideo.PropAutoplay, Arg: "true"},
		{Code: scene.OpClose},
	}}
}

func newVideoWin(t *testing.T, tpl scene.Template) (*Window, *memDriver, *scene.Instance) {
	t.Helper()
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.WindowConfig{Title: "video", Width: 320, Height: 240}); err != nil {
		t.Fatal(err)
	}
	inst := scene.Render(tpl)
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	return w, d, inst
}

// memElemFor 反查 NodeID 对应的内存元素。
func memElemFor(w *Window, d *memDriver, id scene.NodeID) *memElem {
	m := w.nodes[id]
	if m == nil {
		return nil
	}
	return d.elements[m.elem]
}

func videoNodeID(n *scene.Node) scene.NodeID {
	if n == nil {
		return scene.NoNode
	}
	if strings.EqualFold(n.Kind, gxvideo.Kind) {
		return n.ID
	}
	for _, c := range n.Children {
		if id := videoNodeID(c); id != scene.NoNode {
			return id
		}
	}
	return scene.NoNode
}

// TestVideoCreateElement 验证 video 节点创建真实 <video> DOM 元素。
func TestVideoCreateElement(t *testing.T) {
	w, d, inst := newVideoWin(t, videoTpl("a.mp4"))
	id := videoNodeID(inst.Root())
	el := memElemFor(w, d, id)
	if el == nil || el.kind != "video" {
		t.Fatalf("video 节点应建 <video> 元素镜像, el=%+v", el)
	}
	if got := el.attrs["src"]; got != "a.mp4" {
		t.Fatalf("src 应写 DOM 属性, got %v", got)
	}
}

// TestVideoWriteControl 验证命令式写方向（play/pause/seek/...）驱动镜像。
func TestVideoWriteControl(t *testing.T) {
	w, d, inst := newVideoWin(t, videoTpl("a.mp4"))
	id := videoNodeID(inst.Root())

	// autoplay=true 在建节点时应触发 play → paused=false。
	if st, ok := w.VideoState(id); !ok || st.Paused {
		t.Fatalf("autoplay 应播放（paused=false）, st=%+v ok=%v", st, ok)
	}

	// 通过 VideoHandle 命令式写 Props → Present → 增量下发 → 镜像更新。
	var el *scene.Element
	tpl2 := scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: gxvideo.Kind},
		{Code: scene.OpAttr, Key: gxvideo.PropSrc, Arg: "a.mp4"},
		{Code: scene.OpRef, Slot: 0},
		{Code: scene.OpClose},
	}, N: 1}
	inst2 := scene.Render(tpl2, func() any {
		return func(e *scene.Element) { el = e }
	})
	if el == nil {
		t.Fatal("ref 未捕获 Element")
	}
	if err := w.Draw(inst2.Root()); err != nil {
		t.Fatal(err)
	}
	id2 := videoNodeID(inst2.Root())
	v := el.GetVideo()
	if v == nil {
		t.Fatal("GetVideo 应返回句柄")
	}

	// pause → playing=false → 增量 → paused=true。
	v.Pause()
	if err := w.Draw(inst2.Root()); err != nil {
		t.Fatal(err)
	}
	if st, _ := w.VideoState(id2); !st.Paused {
		t.Fatalf("v.pause() 后应 paused=true, st=%+v", st)
	}
	// play → paused=false。
	v.Play()
	if err := w.Draw(inst2.Root()); err != nil {
		t.Fatal(err)
	}
	if st, _ := w.VideoState(id2); st.Paused {
		t.Fatalf("v.play() 后应 paused=false, st=%+v", st)
	}
	// seek → currentTime。
	v.Seek(12.5)
	if err := w.Draw(inst2.Root()); err != nil {
		t.Fatal(err)
	}
	if st, _ := w.VideoState(id2); st.CurrentTime < 12.49 || st.CurrentTime > 12.51 {
		t.Fatalf("v.seek(12.5) 后 currentTime 应 ~12.5, st=%+v", st)
	}
	// muted/loop/rate/volume。
	v.SetMuted(true)
	v.SetLoop(true)
	v.SetPlaybackRate(2)
	v.SetVolume(0.5)
	if err := w.Draw(inst2.Root()); err != nil {
		t.Fatal(err)
	}
	st, _ := w.VideoState(id2)
	if !st.Muted || !st.Loop || st.PlaybackRate != 2 || st.Volume != 0.5 {
		t.Fatalf("muted/loop/rate/volume 未生效, st=%+v", st)
	}
	_ = d
}

// TestVideoStateFromDriver 验证读方向回读驱动注入的实时状态（duration/ended）。
func TestVideoStateFromDriver(t *testing.T) {
	w, d, inst := newVideoWin(t, videoTpl("a.mp4"))
	id := videoNodeID(inst.Root())
	el := memElemFor(w, d, id)
	if el == nil {
		t.Fatal("无 video 镜像")
	}
	d.SetVideoState(el.id, VideoStateData{
		CurrentTime: 7.5, Duration: 20, Volume: 0.8, PlaybackRate: 1,
		Paused: false, Ended: false, Muted: true, Loop: true,
	})
	st, ok := w.VideoState(id)
	if !ok {
		t.Fatal("应读到状态")
	}
	if st.CurrentTime != 7.5 || st.Duration != 20 || !st.Muted || !st.Loop || st.Volume != 0.8 {
		t.Fatalf("状态回读错误: %+v", st)
	}
	// 非 video 节点 / 未知节点返回 ok=false。
	if _, ok := w.VideoState(scene.NoNode); ok {
		t.Fatal("未知节点应 ok=false")
	}
}

// TestVideoMediaEventFields 验证媒体事件经 FiredEvent 回投带 currentTime 等字段。
func TestVideoMediaEventFields(t *testing.T) {
	w, d, inst := newVideoWin(t, videoTpl("a.mp4"))
	id := videoNodeID(inst.Root())
	el := memElemFor(w, d, id)
	if el == nil {
		t.Fatal("无 video 镜像")
	}
	// 注册 timeupdate handler（直接调 Listen 验证字段回投通道）。
	var fired FiredEvent
	d.Listen(el.id, "timeupdate", func(f FiredEvent) { fired = f })
	// memDriver.Fire 触发；媒体字段由调用方填充（js 驱动从 event.target 读）。
	d.Fire(el.id, FiredEvent{Name: "timeupdate", NodeID: id, CurrentTime: 3.2, Duration: 10})
	if fired.CurrentTime != 3.2 || fired.Duration != 10 {
		t.Fatalf("媒体事件字段应回投: %+v", fired)
	}
}
