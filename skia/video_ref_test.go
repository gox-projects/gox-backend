package skia

// video ref 命令式控制端到端测试：通过 ref 拿到 *scene.Element，用
// el.GetVideo().Pause()/Play() 写 Props，Draw 一帧让 syncFromTree 消费，
// 再经 Window.VideoState（app.VideoStater）读回真实解码器状态验证生效。

import (
	"testing"
	"time"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	gxvideo "github.com/robertpanvip/gox-core/runtime/video"
)

// videoNodeID 取节点的稳定身份，供 VideoState 按 NodeID 查解码器状态。
func videoNodeID(n *scene.Node) scene.NodeID {
	if n == nil {
		return scene.NoNode
	}
	return n.ID
}

// TestVideoRefCommandControl 验证命令式 pause/play 真正驱动后端解码器。
func TestVideoRefCommandControl(t *testing.T) {
	requireFFmpeg(t)

	w := NewWindow()
	if err := w.Open(app.WindowConfig{Title: "video-ref", Width: 320, Height: 240}); err != nil {
		t.Fatal(err)
	}
	defer w.Close()

	// 通过 ref 插槽捕获 Element 句柄。
	var captured *scene.Element
	tpl := scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: gxvideo.Kind},
		{Code: scene.OpAttr, Key: gxvideo.PropSrc, Arg: testVideo},
		{Code: scene.OpAttr, Key: gxvideo.PropAutoplay, Arg: "true"},
		{Code: scene.OpAttr, Key: gxvideo.PropLoop, Arg: "true"},
		{Code: scene.OpRef, Slot: 0},
		{Code: scene.OpClose},
	}, N: 1}
	inst := scene.Render(tpl, func() any {
		return func(el *scene.Element) { captured = el }
	})
	defer inst.Dispose()
	if captured == nil {
		t.Fatal("ref 未捕获 Element")
	}
	v := captured.GetVideo()
	if v == nil {
		t.Fatal("video 节点 GetVideo 应返回句柄")
	}

	// 应用注入的能力与真实窗口一致：注入 VideoState + dirty 钩子。
	inst.SetVideoStateCap(w.VideoState)
	inst.SetDirtyHook(func() {})

	// 先画一帧让解码器启动（syncFromTree）。
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(3 * time.Second)
	for {
		if st, ok := w.VideoState(videoNodeID(inst.Root())); ok && st.Duration > 0 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("3 秒内解码器未就绪")
		}
		time.Sleep(20 * time.Millisecond)
		if err := w.Draw(inst.Root()); err != nil {
			t.Fatal(err)
		}
	}

	// 命令式 pause → 写 playing=false → Draw → 解码器应暂停。
	v.Pause()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	st, ok := w.VideoState(videoNodeID(inst.Root()))
	if !ok {
		t.Fatal("pause 后读不到解码器状态")
	}
	if !st.Paused {
		t.Fatalf("v.pause() 应让解码器 paused=true, got %+v", st)
	}
	if v.Paused() != st.Paused {
		t.Fatalf("ref 读回的 paused 应与解码器一致: ref=%v dec=%v", v.Paused(), st.Paused)
	}

	// 命令式 play → 写 playing=true → Draw → 解码器应恢复。
	v.Play()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	st2, ok := w.VideoState(videoNodeID(inst.Root()))
	if !ok {
		t.Fatal("play 后读不到解码器状态")
	}
	if st2.Paused {
		t.Fatalf("v.play() 应让解码器 paused=false, got %+v", st2)
	}
	t.Logf("命令式控制生效：pause→paused=%v, play→paused=%v; duration=%.1fs", st.Paused, st2.Paused, st2.Duration)
}

// TestVideoStateCapability 验证 Window 满足 app.VideoStater 且无解码器时 ok=false。
func TestVideoStateCapability(t *testing.T) {
	var _ app.VideoStater = (*Window)(nil)
	w := NewWindow()
	if _, ok := w.VideoState(scene.NoNode); ok {
		t.Fatal("无解码器的节点应返回 ok=false")
	}
}
