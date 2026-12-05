package rustbackend

// Rust 后端 VideoStater 的 Go 侧测试：
// 验证零值/未打开窗口查询 video 状态安全降级（ok=false，不崩溃、不 cgo 调用），
// 以及 JSON 解析逻辑（经一个可注入的解析辅助）。

import (
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestWindowImplementsVideoStater(t *testing.T) {
	var _ app.VideoStater = (*Window)(nil)
}

func TestVideoStateZeroWindowDegrades(t *testing.T) {
	// 零值 Window（无原生 handle）：VideoState 应安全返回 ok=false，不触发 cgo。
	var w Window
	if st, ok := w.VideoState(scene.NodeID(1)); ok {
		t.Fatalf("零值窗口应 ok=false, got %+v", st)
	}
	if st, ok := w.VideoState(scene.NoNode); ok {
		t.Fatalf("NoNode 应 ok=false, got %+v", st)
	}
}

func TestParseVideoStateJSON(t *testing.T) {
	cases := []struct {
		raw string
		st  scene.VideoState
		ok  bool
	}{
		{
			raw: `{"currentTime":7.5,"duration":20,"volume":1,"playbackRate":2,"paused":false,"ended":false,"muted":true,"loop":true}`,
			st: scene.VideoState{
				CurrentTime: 7.5, Duration: 20, Volume: 1, PlaybackRate: 2,
				Paused: false, Ended: false, Muted: true, Loop: true,
			},
			ok: true,
		},
		{raw: "", ok: false},
		{raw: "not json", ok: false},
	}
	for _, c := range cases {
		got, ok := parseVideoStateJSON(c.raw)
		if ok != c.ok {
			t.Errorf("parseVideoStateJSON(%q) ok=%v, want %v", c.raw, ok, c.ok)
			continue
		}
		if ok && got != c.st {
			t.Errorf("parseVideoStateJSON(%q)=%+v, want %+v", c.raw, got, c.st)
		}
	}
}
