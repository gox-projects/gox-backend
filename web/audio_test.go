package web

// Web 后端 audio 组件测试（native memDriver 镜像）：
// 验证 HTMLAudioElement 的写方向（play/pause/seek/muted/loop/rate/volume）经
// Driver.AudioControl 下发、读方向（AudioState）回读、Window 能力接口。

import (
	"strings"
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
	gxaudio "github.com/robertpanvip/gox-core/runtime/audio"
)

func audioTpl(src string) scene.Template {
	return scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: gxaudio.Kind},
		{Code: scene.OpAttr, Key: gxaudio.PropSrc, Arg: src},
		{Code: scene.OpAttr, Key: gxaudio.PropAutoplay, Arg: "true"},
		{Code: scene.OpClose},
	}}
}

func audioNodeID(n *scene.Node) scene.NodeID {
	if n == nil {
		return scene.NoNode
	}
	if strings.EqualFold(n.Kind, gxaudio.Kind) {
		return n.ID
	}
	for _, c := range n.Children {
		if id := audioNodeID(c); id != scene.NoNode {
			return id
		}
	}
	return scene.NoNode
}

// TestAudioCreateElement 验证 audio 节点创建真实 <audio> DOM 元素镜像。
func TestAudioCreateElement(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.WindowConfig{Title: "audio", Width: 320, Height: 240}); err != nil {
		t.Fatal(err)
	}
	inst := scene.Render(audioTpl("a.mp3"))
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	id := audioNodeID(inst.Root())
	el := memElemFor(w, d, id)
	if el == nil || el.kind != "audio" {
		t.Fatalf("audio 节点应建 <audio> 元素镜像, el=%+v", el)
	}
	if got := el.attrs["src"]; got != "a.mp3" {
		t.Fatalf("src 应写 DOM 属性, got %v", got)
	}
	// autoplay 应触发 play → paused=false。
	if st, ok := w.AudioState(id); !ok || st.Paused {
		t.Fatalf("autoplay 应播放, st=%+v ok=%v", st, ok)
	}
}

// TestAudioWriteControl 验证命令式写方向经 driver 下发到镜像，并能回读。
func TestAudioWriteControl(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.WindowConfig{Title: "audio-ref", Width: 320, Height: 240}); err != nil {
		t.Fatal(err)
	}
	var el *scene.Element
	tpl := scene.Template{Ops: []scene.Op{
		{Code: scene.OpElem, Arg: gxaudio.Kind},
		{Code: scene.OpAttr, Key: gxaudio.PropSrc, Arg: "a.mp3"},
		{Code: scene.OpRef, Slot: 0},
		{Code: scene.OpClose},
	}, N: 1}
	inst := scene.Render(tpl, func() any {
		return func(e *scene.Element) { el = e }
	})
	if el == nil {
		t.Fatal("ref 未捕获 Element")
	}
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	id := audioNodeID(inst.Root())
	a := el.GetAudio()
	if a == nil {
		t.Fatal("GetAudio 应返回句柄")
	}

	// pause → playing=false → paused=true。
	a.Pause()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	if st, _ := w.AudioState(id); !st.Paused {
		t.Fatalf("a.pause() 后应 paused=true, st=%+v", st)
	}
	// play → paused=false。
	a.Play()
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	if st, _ := w.AudioState(id); st.Paused {
		t.Fatalf("a.play() 后应 paused=false, st=%+v", st)
	}
	// seek → currentTime。
	a.Seek(12.5)
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	if st, _ := w.AudioState(id); st.CurrentTime < 12.49 || st.CurrentTime > 12.51 {
		t.Fatalf("a.seek(12.5) 后 currentTime 应 ~12.5, st=%+v", st)
	}
	// muted/loop/rate/volume。
	a.SetMuted(true)
	a.SetLoop(true)
	a.SetPlaybackRate(2)
	a.SetVolume(0.5)
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	st, _ := w.AudioState(id)
	if !st.Muted || !st.Loop || st.PlaybackRate != 2 || st.Volume != 0.5 {
		t.Fatalf("muted/loop/rate/volume 未生效, st=%+v", st)
	}
}

// TestAudioStateFromDriver 验证读方向回读驱动注入的实时状态。
func TestAudioStateFromDriver(t *testing.T) {
	d := newMemDriver()
	w := NewWithDriver(d)
	if err := w.Open(app.WindowConfig{Title: "audio-state", Width: 320, Height: 240}); err != nil {
		t.Fatal(err)
	}
	inst := scene.Render(audioTpl("a.mp3"))
	if err := w.Draw(inst.Root()); err != nil {
		t.Fatal(err)
	}
	id := audioNodeID(inst.Root())
	m := memElemFor(w, d, id)
	if m == nil {
		t.Fatal("无 audio 镜像")
	}
	d.SetAudioState(m.id, AudioStateData{
		CurrentTime: 7.5, Duration: 20, Volume: 0.8, PlaybackRate: 1,
		Paused: false, Ended: false, Muted: true, Loop: true,
	})
	st, ok := w.AudioState(id)
	if !ok {
		t.Fatal("应读到状态")
	}
	if st.CurrentTime != 7.5 || st.Duration != 20 || !st.Muted || !st.Loop || st.Volume != 0.8 {
		t.Fatalf("状态回读错误: %+v", st)
	}
	if _, ok := w.AudioState(scene.NoNode); ok {
		t.Fatal("未知节点应 ok=false")
	}
}

// TestWindowIsAudioStater 验证 Web Window 实现 app.AudioStater 接口。
func TestWindowIsAudioStater(t *testing.T) {
	w := NewWithDriver(newMemDriver())
	var _ app.AudioStater = w
}
