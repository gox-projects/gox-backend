package rustbackend

// 录屏编码管线（Go 侧编排 ffmpeg）：基于 capture.rs 的真实抓屏帧流，
// 输出 MP4 / GIF / WebP。不塞进 Rust 静态库，避免链接庞大编解码库。

import (
	"bytes"
	"errors"
	"fmt"
	"image"
	"io"
	"os"
	"os/exec"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"time"
)

type RecordFormat string

const (
	FormatMP4  RecordFormat = "mp4"
	FormatGIF  RecordFormat = "gif"
	FormatWebP RecordFormat = "webp"
)

type RecorderConfig struct {
	Rect   image.Rectangle // 抓取区域（虚拟桌面物理像素）
	FPS    int
	Format RecordFormat
	Output string // 输出文件路径
	FFmpeg string // 可选，默认从 PATH / GX_FFMPEG 查找
	Audio  bool   // 是否采集系统声音（探测到音频源才生效，否则静默降级为纯视频）
}

type ScreenRecorder struct {
	cfg      RecorderConfig
	w, h     int
	audioSrc string // 探测到的系统声音源（"" = 纯视频）
	cmd      *exec.Cmd
	stdin    io.WriteCloser
	stop     chan struct{}
	done     chan error
	stderr   bytes.Buffer
	mu       sync.Mutex
	running  bool
}

func resolveFFmpeg(hint string) (string, error) {
	if hint != "" {
		return hint, nil
	}
	if env := os.Getenv("GX_FFMPEG"); env != "" {
		return env, nil
	}
	return exec.LookPath("ffmpeg")
}

// ffmpeg 是否支持 libx264；不支持时 MP4 回退到 mpeg4（兼容性优先）。
func ffmpegHasLibx264(bin string) bool {
	out, err := exec.Command(bin, "-hide_banner", "-encoders").Output()
	if err != nil {
		return false
	}
	return bytes.Contains(out, []byte("libx264"))
}

// detectAudioSource 探测可用的系统声音采集源；失败返回 ""（纯视频降级）。
// Linux：PulseAudio/PipeWire 默认输出的 monitor 设备（录系统声音，无需麦克风）。
func detectAudioSource() string {
	switch runtime.GOOS {
	case "linux":
		out, err := exec.Command("pactl", "get-default-sink").Output()
		if err != nil {
			return ""
		}
		sink := strings.TrimSpace(string(out))
		if sink == "" {
			return ""
		}
		// monitor 源存在性校验
		name := sink + ".monitor"
		if err := exec.Command("pactl", "list", "short", "sources").Run(); err != nil {
			return ""
		}
		list, _ := exec.Command("pactl", "list", "short", "sources").Output()
		if !bytes.Contains(list, []byte(name)) {
			return ""
		}
		return name
	case "windows":
		// 依赖 dshow 虚拟声卡（virtual-audio-capturer），未安装时静默降级
		return ""
	case "darwin":
		// avfoundation 需要黑魔声卡 / ScreenCaptureKit，暂不启用
		return ""
	}
	return ""
}

func ffmpegArgs(cfg RecorderConfig, w, h int, audioSrc string) []string {
	args := []string{"-y", "-hide_banner", "-loglevel", "error",
		"-f", "rawvideo", "-pix_fmt", "rgba", "-s", fmt.Sprintf("%dx%d", w, h),
		"-r", fmt.Sprintf("%d", cfg.FPS), "-i", "pipe:0"}
	if audioSrc != "" {
		// 第二输入：系统声音；显式映射避免 ffmpeg 自动挑选
		args = append(args, "-f", "pulse", "-i", audioSrc, "-map", "0:v", "-map", "1:a")
	}
	switch cfg.Format {
	case FormatGIF:
		// 单遍调色板量化（适合短录屏 / 动图）
		args = append(args, "-vf", "split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse",
			"-loop", "0", cfg.Output)
	case FormatWebP:
		args = append(args, "-c:v", "libwebp", "-q:v", "80", "-loop", "0", cfg.Output)
	default: // MP4
		bin, _ := resolveFFmpeg(cfg.FFmpeg)
		if bin != "" && ffmpegHasLibx264(bin) {
			args = append(args, "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p")
		} else {
			args = append(args, "-c:v", "mpeg4", "-q:v", "5", "-pix_fmt", "yuv420p")
		}
		if audioSrc != "" {
			args = append(args, "-c:a", "aac", "-b:a", "128k")
		}
		args = append(args, "-movflags", "+faststart", cfg.Output)
	}
	return args
}

// NewScreenRecorder 创建录屏器（尚未启动）。
func NewScreenRecorder(cfg RecorderConfig) (*ScreenRecorder, error) {
	if cfg.FPS <= 0 {
		cfg.FPS = 15
	}
	if cfg.Format == "" {
		cfg.Format = FormatMP4
	}
	if cfg.Output == "" {
		return nil, errors.New("必须指定输出文件")
	}
	bin, err := resolveFFmpeg(cfg.FFmpeg)
	if err != nil {
		return nil, errors.New("未找到 ffmpeg: " + err.Error())
	}
	cfg.FFmpeg = bin
	w, h := cfg.Rect.Dx(), cfg.Rect.Dy()
	if w <= 0 || h <= 0 {
		return nil, errors.New("录制区域为空")
	}
	// yuv420p 要求偶数宽高
	w -= w % 2
	h -= h % 2
	return &ScreenRecorder{cfg: cfg, w: w, h: h}, nil
}

// Start 启动 ffmpeg 与抓屏采集。
func (r *ScreenRecorder) Start() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.running {
		return errors.New("录屏已启动")
	}
	// 系统声音源在启动时探测一次：失败静默降级为纯视频
	if r.cfg.Audio {
		r.audioSrc = detectAudioSource()
	} else {
		r.audioSrc = ""
	}
	args := ffmpegArgs(r.cfg, r.w, r.h, r.audioSrc)
	cmd := exec.Command(r.cfg.FFmpeg, args...)
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	r.stderr.Reset()
	cmd.Stderr = &r.stderr
	if err := cmd.Start(); err != nil {
		return err
	}
	r.cmd = cmd
	r.stdin = stdin
	r.stop = make(chan struct{})
	r.done = make(chan error, 1)
	r.running = true

	go func() {
		defer stdin.Close()
		ticker := time.NewTicker(time.Second / time.Duration(r.cfg.FPS))
		defer ticker.Stop()
		for {
			select {
			case <-r.stop:
				r.done <- nil
				return
			case <-ticker.C:
				img, err := CaptureScreenRect(r.cfg.Rect.Min.X, r.cfg.Rect.Min.Y, r.w, r.h)
				if err != nil || img == nil {
					continue
				}
				if _, err := stdin.Write(img.Pix[:r.w*r.h*4]); err != nil {
					r.done <- err
					return
				}
			}
		}
	}()
	return nil
}

// Stop 停止采集并等待 ffmpeg 完成编码，返回输出文件路径。
func (r *ScreenRecorder) Stop() (string, error) {
	r.mu.Lock()
	if !r.running {
		r.mu.Unlock()
		return "", errors.New("录屏未启动")
	}
	r.running = false
	stop, done, cmd := r.stop, r.done, r.cmd
	r.mu.Unlock()

	close(stop)
	collectErr := <-done
	waitErr := cmd.Wait()
	if collectErr != nil {
		return "", collectErr
	}
	if waitErr != nil {
		return "", fmt.Errorf("ffmpeg 编码失败: %v: %s", waitErr, r.stderr.String())
	}
	st, err := os.Stat(r.cfg.Output)
	if err != nil || st.Size() == 0 {
		return "", errors.New("录屏产物为空")
	}
	return r.cfg.Output, nil
}

// VideoInfo 返回视频时长（秒）与是否含音轨。
func VideoInfo(path string) (dur float64, hasAudio bool, err error) {
	probe := exec.Command("ffprobe", "-v", "error", "-show_entries",
		"format=duration:stream=codec_type", "-of", "json", path)
	out, err := probe.Output()
	if err != nil {
		return 0, false, fmt.Errorf("ffprobe 失败: %v", err)
	}
	hasAudio = bytes.Contains(out, []byte(`"audio"`))
	// duration 字段提取（JSON 值带引号："duration": "2.000000"）
	i := bytes.Index(out, []byte(`"duration"`))
	if i < 0 {
		return 0, hasAudio, nil
	}
	s := string(out[i+len(`"duration"`):])
	s = strings.TrimLeft(s, ` ":`)
	j := strings.IndexAny(s, `"`)
	if j < 0 {
		return 0, hasAudio, nil
	}
	dur, _ = strconv.ParseFloat(strings.TrimSpace(s[:j]), 64)
	return dur, hasAudio, nil
}

// TrimVideo 精准剪辑（重编码保音轨），写 dst；start/end 为秒。
func TrimVideo(src string, start, end float64, dst string) error {
	bin, err := resolveFFmpeg("")
	if err != nil {
		return err
	}
	dur, _, err := VideoInfo(src)
	if err != nil {
		return err
	}
	if start < 0 {
		start = 0
	}
	if end <= 0 || end > dur {
		end = dur
	}
	if end-start < 0.05 {
		return errors.New("剪辑区间过短")
	}
	args := []string{"-y", "-hide_banner", "-loglevel", "error",
		"-ss", fmt.Sprintf("%.3f", start), "-to", fmt.Sprintf("%.3f", end), "-i", src}
	if ffmpegHasLibx264(bin) {
		args = append(args, "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac")
	} else {
		args = append(args, "-c:v", "mpeg4", "-q:v", "5", "-pix_fmt", "yuv420p", "-c:a", "aac")
	}
	args = append(args, "-movflags", "+faststart", dst)
	cmd := exec.Command(bin, args...)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("ffmpeg 剪辑失败: %v: %s", err, stderr.String())
	}
	st, err := os.Stat(dst)
	if err != nil || st.Size() == 0 {
		return errors.New("剪辑产物为空")
	}
	return nil
}

// VideoPoster 提取视频首帧为 PNG 海报图。
func VideoPoster(src, dst string) error {
	bin, err := resolveFFmpeg("")
	if err != nil {
		return err
	}
	cmd := exec.Command(bin, "-y", "-hide_banner", "-loglevel", "error",
		"-i", src, "-frames:v", "1", dst)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("提取海报失败: %v: %s", err, stderr.String())
	}
	return nil
}

// EncodeFrames 把已有 RGBA 帧序列编码为文件（用于离线导出 / 帧序列录制）。
func EncodeFrames(frames []*image.RGBA, cfg RecorderConfig) error {
	if len(frames) == 0 {
		return errors.New("无帧可编码")
	}
	bin, err := resolveFFmpeg(cfg.FFmpeg)
	if err != nil {
		return err
	}
	cfg.FFmpeg = bin
	w, h := frames[0].Bounds().Dx(), frames[0].Bounds().Dy()
	w -= w % 2
	h -= h % 2
	cmd := exec.Command(bin, ffmpegArgs(cfg, w, h, "")...)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	for _, f := range frames {
		if f == nil {
			continue
		}
		rgba := toRGBA(f)
		if rgba.Bounds().Dx() != w || rgba.Bounds().Dy() != h {
			continue
		}
		if _, err := stdin.Write(rgba.Pix[:w*h*4]); err != nil {
			break
		}
	}
	stdin.Close()
	if err := cmd.Wait(); err != nil {
		return fmt.Errorf("ffmpeg 编码失败: %v: %s", err, stderr.String())
	}
	st, err := os.Stat(cfg.Output)
	if err != nil || st.Size() == 0 {
		return errors.New("编码产物为空")
	}
	return nil
}
