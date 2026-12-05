package skia

import (
	"runtime"
	"testing"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
	gxaudio "github.com/robertpanvip/gox-core/runtime/audio"
)

func TestParseAudioVolume(t *testing.T) {
	if got := parseVolume(""); got != 1 {
		t.Fatalf("空值应回退 1, got %v", got)
	}
	if got := parseVolume("0.4"); got != 0.4 {
		t.Fatalf("got %v", got)
	}
	if got := parseVolume("-1"); got != 0 {
		t.Fatalf("下限应 0, got %v", got)
	}
	if got := parseVolume("5"); got != 1 {
		t.Fatalf("上限应 1, got %v", got)
	}
	if got := parseVolume("bad"); got != 1 {
		t.Fatalf("非法应回退 1, got %v", got)
	}
}

func TestParseAudioRate(t *testing.T) {
	if got := parseRate(""); got != 1 {
		t.Fatalf("空值应回退 1, got %v", got)
	}
	if got := parseRate("2"); got != 2 {
		t.Fatalf("got %v", got)
	}
	if got := parseRate("0"); got != 1 {
		t.Fatalf("<=0 应回退 1, got %v", got)
	}
	if got := parseRate("bad"); got != 1 {
		t.Fatalf("非法应回退 1, got %v", got)
	}
}

func TestAudioPlatformOutput(t *testing.T) {
	fmtOut, dev := platformOutput()
	switch runtime.GOOS {
	case "linux":
		if fmtOut != "pulse" || dev != "default" {
			t.Fatalf("linux 应 pulse/default, got %s/%s", fmtOut, dev)
		}
	case "darwin":
		if fmtOut != "coreaudio" {
			t.Fatalf("darwin 应 coreaudio, got %s", fmtOut)
		}
	case "windows":
		if fmtOut != "wasapi" {
			t.Fatalf("windows 应 wasapi, got %s", fmtOut)
		}
	}
}

func TestAudioPropBool(t *testing.T) {
	props := map[string]any{
		gxaudio.PropLoop:  "true",
		gxaudio.PropPlaying: true,
	}
	if !audioBool(props, gxaudio.PropLoop) {
		t.Fatal("loop=true 应为真")
	}
	if !audioBool(props, gxaudio.PropPlaying) {
		t.Fatal("playing=true(bool) 应为真")
	}
	if audioBool(props, gxaudio.PropMuted) {
		t.Fatal("缺失的 muted 应为假")
	}
}

// TestWindowImplementsAudioStater 验证 Skia Window 实现 app.AudioStater。
func TestWindowImplementsAudioStater(t *testing.T) {
	var _ interface {
		AudioState(scene.NodeID) (scene.AudioState, bool)
	} = (*Window)(nil)
}
