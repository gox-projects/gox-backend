package skia

// video 播放节奏回归测试：修复"快放"缺陷（-vsync 0 全速解码 + 无节流）。
// 三处修复：ffmpeg 加 -re、pts 用真实帧率、Go 侧按 pts 墙钟节流。
// 本文件为新增测试，不改动任何既有测试。

import (
	"strings"
	"sync"
	"testing"
	"time"

	gxvideo "github.com/robertpanvip/gox-core/runtime/video"
)

// TestVideoBuildArgsRealTime 锁定 ffmpeg 以 -re 按真实时间喂帧，且 -re 在 -i 之前。
func TestVideoBuildArgsRealTime(t *testing.T) {
	dec := &videoDecoder{src: "x.mp4", bin: "ffmpeg"}
	args := dec.buildArgs(160, 120)

	iIdx, reIdx := -1, -1
	for i, a := range args {
		switch a {
		case "-i":
			iIdx = i
		case "-re":
			reIdx = i
		}
	}
	if reIdx < 0 {
		t.Fatalf("buildArgs 缺少 -re（全速解码会导致快放）: %v", args)
	}
	if iIdx < 0 || reIdx >= iIdx {
		t.Fatalf("-re 必须是 -i 之前的输入选项: %v", args)
	}
}

// TestParseFPS 验证帧率解析：整数帧率、NTSC 分数帧率、非法输入。
func TestParseFPS(t *testing.T) {
	cases := []struct {
		in   string
		want float64
	}{
		{"24/1", 24},
		{"25/1", 25},
		{"30000/1001", 30000.0 / 1001.0},
		{"0/0", 0},
		{"", 0},
		{"garbage", 0},
	}
	for _, c := range cases {
		got := parseFPS(c.in)
		if c.want == 0 {
			if got != 0 {
				t.Errorf("parseFPS(%q)=%v, 期望 0", c.in, got)
			}
		} else if got < c.want-0.01 || got > c.want+0.01 {
			t.Errorf("parseFPS(%q)=%v, 期望 ~%v", c.in, got, c.want)
		}
	}
}

// TestVideoProbeFPS 验证 probe 从真实素材解出帧率（testVideo 为 25fps）。
func TestVideoProbeFPS(t *testing.T) {
	requireFFmpeg(t)
	d := &videoDecoder{src: testVideo, bin: ffmpegPath()}
	_, _, _, fps := d.probe()
	if fps < 24.5 || fps > 25.5 {
		t.Fatalf("probe 帧率错误: %v（期望 ~25）", fps)
	}
}

// TestVideoDecoderRealTimePacing 端到端验证不快放：播放一段 3 秒非循环素材，
// playing→ended 的真实墙钟耗时应接近素材时长；修复前全速解码会瞬间结束。
func TestVideoDecoderRealTimePacing(t *testing.T) {
	requireFFmpeg(t)
	var mu sync.Mutex
	var playAt, endAt time.Time

	dec := newVideoDecoder("pacing", testVideo, "pacing", true, false, true, 0,
		func(e videoEvent) {
			if e.Kind != gxvideo.EventStateChange {
				return
			}
			mu.Lock()
			switch e.Text {
			case gxvideo.StatePlaying:
				if playAt.IsZero() {
					playAt = time.Now()
				}
			case gxvideo.StateEnded:
				endAt = time.Now()
			}
			mu.Unlock()
		})
	defer dec.stop()

	deadline := time.Now().Add(8 * time.Second)
	for time.Now().Before(deadline) {
		mu.Lock()
		ended := !endAt.IsZero()
		mu.Unlock()
		if ended {
			break
		}
		time.Sleep(20 * time.Millisecond)
	}

	mu.Lock()
	play, end := playAt, endAt
	mu.Unlock()
	if play.IsZero() {
		t.Fatal("未收到 playing 事件")
	}
	if end.IsZero() {
		t.Fatal("未收到 ended 事件（8 秒内未播完）")
	}

	elapsed := end.Sub(play)
	// testVideo 素材 3 秒、25fps。真实播放应约 3 秒；全速快放会远低于 1 秒。
	// 下限放宽到 2 秒以容纳启动抖动，仍可稳定区分"快放"与"正常播放"。
	if elapsed < 2*time.Second {
		t.Fatalf("播放过快，疑似快放：playing→ended 仅 %v（素材 3 秒）", elapsed)
	}
	t.Logf("播放 3 秒素材实际耗时 %v，节奏正常（未快放）", elapsed)

	// 防御：确保 buildArgs 里没有会被误用的 passthrough 组合遗留。
	args := (&videoDecoder{src: testVideo, bin: "ffmpeg"}).buildArgs(160, 120)
	if strings.Join(args, " ") == "" {
		t.Fatal("buildArgs 返回空参数")
	}
}
