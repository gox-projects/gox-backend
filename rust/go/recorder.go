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
}

type ScreenRecorder struct {
	cfg     RecorderConfig
	w, h    int
	cmd     *exec.Cmd
	stdin   io.WriteCloser
	stop    chan struct{}
	done    chan error
	stderr  bytes.Buffer
	mu      sync.Mutex
	running bool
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

func ffmpegArgs(cfg RecorderConfig, w, h int) []string {
	args := []string{"-y", "-hide_banner", "-loglevel", "error",
		"-f", "rawvideo", "-pix_fmt", "rgba", "-s", fmt.Sprintf("%dx%d", w, h),
		"-r", fmt.Sprintf("%d", cfg.FPS), "-i", "pipe:0"}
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
	args := ffmpegArgs(r.cfg, r.w, r.h)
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
	cmd := exec.Command(bin, ffmpegArgs(cfg, w, h)...)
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
