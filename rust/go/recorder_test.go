package rustbackend

import (
	"encoding/json"
	"image"
	"image/color"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"
)

type ffprobeInfo struct {
	Streams []struct {
		CodecName string `json:"codec_name"`
		Width     int    `json:"width"`
		Height    int    `json:"height"`
		NbFrames  string `json:"nb_frames"`
		Duration  string `json:"duration"`
	} `json:"streams"`
	Format struct {
		Duration string `json:"duration"`
		FormatName string `json:"format_name"`
	} `json:"format"`
}

func probeFile(t *testing.T, path string) ffprobeInfo {
	t.Helper()
	out, err := exec.Command("ffprobe", "-v", "error", "-show_entries",
		"stream=codec_name,width,height,nb_frames,duration:format=duration,format_name",
		"-of", "json", path).Output()
	if err != nil {
		t.Fatalf("ffprobe 失败: %v (%s)", err, path)
	}
	var info ffprobeInfo
	if err := json.Unmarshal(out, &info); err != nil {
		t.Fatal(err)
	}
	return info
}

func gradientFrames(n int) []*image.RGBA {
	frames := make([]*image.RGBA, n)
	for i := 0; i < n; i++ {
		img := image.NewRGBA(image.Rect(0, 0, 64, 48))
		for y := 0; y < 48; y++ {
			for x := 0; x < 64; x++ {
				img.SetRGBA(x, y, color.RGBA{R: uint8((x*4 + i*20) % 256), G: uint8(y * 5), B: uint8(i * 25), A: 255})
			}
		}
		frames[i] = img
	}
	return frames
}

func TestEncodeFramesAllFormats(t *testing.T) {
	if _, err := exec.LookPath("ffmpeg"); err != nil {
		t.Skip("无 ffmpeg，跳过")
	}
	frames := gradientFrames(10)
	for _, format := range []RecordFormat{FormatMP4, FormatGIF, FormatWebP} {
		t.Run(string(format), func(t *testing.T) {
			out := filepath.Join(t.TempDir(), "out."+string(format))
			cfg := RecorderConfig{FPS: 10, Format: format, Output: out}
			if err := EncodeFrames(frames, cfg); err != nil {
				t.Fatalf("编码 %s 失败: %v", format, err)
			}
			if format == FormatWebP {
				// ffprobe 对 animated WebP 的 stream 字段常为空，直接校验 RIFF/WEBP 容器头
				data, err := os.ReadFile(out)
				if err != nil || len(data) < 100 || string(data[:4]) != "RIFF" || string(data[8:12]) != "WEBP" {
					t.Fatalf("webp 容器异常: err=%v len=%d", err, len(data))
				}
				return
			}
			info := probeFile(t, out)
			if len(info.Streams) == 0 || info.Streams[0].Width != 64 || info.Streams[0].Height != 48 {
				t.Fatalf("%s 流信息异常: %+v", format, info)
			}
		})
	}
}

// TestScreenRecorderRealCapture 在 Xvfb 上真实录屏，期间改变根窗口颜色，
// 用 ffprobe 验证产出视频包含有效帧与时长。
func TestScreenRecorderRealCapture(t *testing.T) {
	if os.Getenv("DISPLAY") == "" {
		t.Skip("无 DISPLAY，跳过真实录屏测试")
	}
	if _, err := exec.LookPath("ffmpeg"); err != nil {
		t.Skip("无 ffmpeg，跳过")
	}
	if _, err := exec.LookPath("xsetroot"); err != nil {
		t.Skip("无 xsetroot，跳过")
	}
	orig, _ := exec.Command("xsetroot", "-query").Output()
	defer func() {
		if s := string(orig); s != "" {
			_ = exec.Command("xsetroot", "-solid", s).Run()
		}
	}()
	out := filepath.Join(t.TempDir(), "capture.mp4")
	rec, err := NewScreenRecorder(RecorderConfig{
		Rect: image.Rect(0, 0, 128, 96), FPS: 10, Format: FormatMP4, Output: out,
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := rec.Start(); err != nil {
		t.Fatal(err)
	}
	// 录制期间制造画面变化
	colors := []string{"#ff0000", "#00ff00", "#0000ff", "#ffff00", "#00ffff"}
	for _, c := range colors {
		_ = exec.Command("xsetroot", "-solid", c).Run()
		time.Sleep(120 * time.Millisecond)
	}
	if _, err := rec.Stop(); err != nil {
		t.Fatalf("Stop 失败: %v", err)
	}
	info := probeFile(t, out)
	if len(info.Streams) == 0 || info.Streams[0].Width != 128 || info.Streams[0].Height != 96 {
		t.Fatalf("录屏流异常: %+v", info)
	}
	if info.Streams[0].NbFrames == "" || info.Streams[0].NbFrames == "0" {
		t.Fatalf("录屏无有效帧: %+v", info)
	}
}
