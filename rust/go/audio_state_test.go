package rustbackend

// Rust 后端 AudioStater 的 Go 侧测试：
// 验证零值窗口降级 + JSON 解析逻辑。

import (
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestWindowImplementsAudioStater(t *testing.T) {
	var _ app.AudioStater = (*Window)(nil)
}

func TestAudioStateZeroWindowDegrades(t *testing.T) {
	var w Window
	if st, ok := w.AudioState(scene.NodeID(1)); ok {
		t.Fatalf("零值窗口应 ok=false, got %+v", st)
	}
	if st, ok := w.AudioState(scene.NoNode); ok {
		t.Fatalf("NoNode 应 ok=false, got %+v", st)
	}
}

func TestParseAudioStateJSON(t *testing.T) {
	cases := []struct {
		raw string
		st  scene.AudioState
		ok  bool
	}{
		{
			raw: `{"currentTime":7.5,"duration":20,"volume":0.8,"playbackRate":2,"paused":false,"ended":false,"muted":true,"loop":true}`,
			st: scene.AudioState{
				CurrentTime: 7.5, Duration: 20, Volume: 0.8, PlaybackRate: 2,
				Paused: false, Ended: false, Muted: true, Loop: true,
			},
			ok: true,
		},
		{raw: "", ok: false},
		{raw: "not json", ok: false},
	}
	for _, c := range cases {
		got, ok := parseAudioStateJSON(c.raw)
		if ok != c.ok {
			t.Errorf("parseAudioStateJSON(%q) ok=%v, want %v", c.raw, ok, c.ok)
			continue
		}
		if ok && got != c.st {
			t.Errorf("parseAudioStateJSON(%q)=%+v, want %+v", c.raw, got, c.st)
		}
	}
}
