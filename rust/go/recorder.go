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
	"path/filepath"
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
	Camera bool   // 是否叠加摄像头画中画（探测到摄像头才生效，否则静默降级）
	// CameraDev 显式指定摄像头输入规格 "格式:设备"，如 "v4l2:/dev/video0"；
	// 测试可注入 "lavfi:testsrc2=size=320x240:rate=30"。空则自动探测。
	CameraDev string
}

type ScreenRecorder struct {
	cfg      RecorderConfig
	w, h     int
	audioSrc string // 探测到的系统声音源（"" = 纯视频）
	camSrc   string // 探测到的摄像头输入规格（"" = 无画中画）
	// 分段实现暂停：暂停 = 当前 ffmpeg 收 SIGINT 收尾成段文件，继续 =
	// 新起一段。Stop 时 concat 合并（同编码参数，-c copy 无损）。
	segIdx   int
	segPaths []string
	cmd      *exec.Cmd
	stdin    io.WriteCloser
	stop     chan struct{}
	done     chan error
	stderr   bytes.Buffer
	mu       sync.Mutex
	active   bool // 录制会话存活（Start..Stop）
	running  bool // 当前分段 pump 存活
	paused   bool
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
	probeCmd := exec.Command(bin, "-hide_banner", "-encoders")
	hideConsole(probeCmd)
	out, err := probeCmd.Output()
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

// detectCameraSource 探测可用的摄像头输入规格；失败返回 ""（无画中画降级）。
// 显式 CameraDev 优先（格式:设备），测试可注入 lavfi 假源。
func detectCameraSource(dev string) string {
	if dev != "" {
		return dev
	}
	switch runtime.GOOS {
	case "linux":
		if _, err := os.Stat("/dev/video0"); err == nil {
			return "v4l2:/dev/video0"
		}
	}
	return ""
}

// camInputArgs 摄像头输入参数对：-f <fmt> -i <dev>（camSpec 形如 "v4l2:/dev/video0"）。
func camInputArgs(camSpec string) []string {
	i := strings.Index(camSpec, ":")
	if i < 0 {
		return []string{"-f", "v4l2", "-i", camSpec}
	}
	return []string{"-f", camSpec[:i], "-i", camSpec[i+1:]}
}

// ffmpegArgs 组装编码参数。audioSrc/camSrc 为 "" 表示该项缺失。
// 输入序：0=屏幕 rawvideo 管道；有摄像头时 1=摄像头；有音频时为最后一个输入。
func ffmpegArgs(cfg RecorderConfig, w, h int, audioSrc, camSrc string) []string {
	args := []string{"-y", "-hide_banner", "-loglevel", "error",
		"-f", "rawvideo", "-pix_fmt", "rgba", "-s", fmt.Sprintf("%dx%d", w, h),
		"-r", fmt.Sprintf("%d", cfg.FPS), "-i", "pipe:0"}
	audioIdx := -1
	if camSrc != "" {
		args = append(args, camInputArgs(camSrc)...)
	}
	if audioSrc != "" {
		audioIdx = len(args) // 该 -i 完成后音频输入的序号
		args = append(args, "-f", "pulse", "-i", audioSrc)
	}
	// 视频滤镜链：摄像头画中画（右下角 1/5 大小、边距 24px）→ 格式化滤镜。
	// overlay 必须带 shortest=1：主视频（管道）EOF 后若不收尾，ffmpeg 会
	// 继续消费摄像头流把产物无限拉长（实测 1s 录制产出 13.5s）。
	pip := ""
	if camSrc != "" {
		pip = fmt.Sprintf("[1:v]scale=iw/%d:-1[cam];[0:v][cam]overlay=W-w-%d:H-h-%d:shortest=1[base];",
			5, 24, 24)
	}
	switch cfg.Format {
	case FormatGIF:
		vf := "split[s0][s1];[s0]palettegen[p];[s1][p]paletteuse"
		if camSrc != "" {
			// 先叠 PIP 再进调色板，输出与预览一致（gif 无音轨）
			args = append(args, "-filter_complex", pip+"[base]"+vf, "-map", "[vout]")
		} else {
			args = append(args, "-vf", vf)
		}
		args = append(args, "-loop", "0", cfg.Output)
	case FormatWebP:
		if camSrc != "" {
			args = append(args, "-filter_complex", pip+"[base]null[vout]", "-map", "[vout]")
		}
		args = append(args, "-c:v", "libwebp", "-q:v", "80", "-loop", "0", cfg.Output)
	default: // MP4
		bin, _ := resolveFFmpeg(cfg.FFmpeg)
		if bin != "" && ffmpegHasLibx264(bin) {
			args = append(args, "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p")
		} else {
			args = append(args, "-c:v", "mpeg4", "-q:v", "5", "-pix_fmt", "yuv420p")
		}
		if camSrc != "" {
			args = append(args, "-filter_complex", pip+"[base]null[vout]", "-map", "[vout]")
		}
		if audioSrc != "" {
			if camSrc == "" {
				// 用了 -map 就必须显式映射全部输出流
				args = append(args, "-map", "0:v")
			}
			args = append(args, "-map", fmt.Sprintf("%d:a", audioIdx), "-c:a", "aac", "-b:a", "128k")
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
	if r.active {
		return errors.New("录屏已启动")
	}
	// 系统声音源在启动时探测一次：失败静默降级为纯视频
	if r.cfg.Audio {
		r.audioSrc = detectAudioSource()
	} else {
		r.audioSrc = ""
	}
	// 摄像头源同样启动时探测：失败静默降级为无画中画
	r.camSrc = detectCameraSource(r.cfg.CameraDev)
	r.segIdx = 0
	r.segPaths = nil
	r.paused = false
	r.active = true
	return r.startSegmentLocked()
}

// segOutput 第 i 段的分段文件路径（与最终产物同扩展名/编码参数）。
func (r *ScreenRecorder) segOutput(i int) string {
	return r.cfg.Output + fmt.Sprintf(".seg%03d", i) + filepath.Ext(r.cfg.Output)
}

// startSegmentLocked 启动一段新的 ffmpeg 进程与抓屏 pump（调用方持锁）。
func (r *ScreenRecorder) startSegmentLocked() error {
	segCfg := r.cfg
	segCfg.Output = r.segOutput(r.segIdx)
	args := ffmpegArgs(segCfg, r.w, r.h, r.audioSrc, r.camSrc)
	cmd := exec.Command(r.cfg.FFmpeg, args...)
	hideConsole(cmd)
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
	r.running = true
	stop := make(chan struct{})
	done := make(chan error, 1)
	r.stop = stop
	r.done = done

	go func() {
		defer stdin.Close()
		ticker := time.NewTicker(time.Second / time.Duration(r.cfg.FPS))
		defer ticker.Stop()
		for {
			select {
			case <-stop:
				done <- nil
				return
			case <-ticker.C:
				img, err := CaptureScreenRect(r.cfg.Rect.Min.X, r.cfg.Rect.Min.Y, r.w, r.h)
				if err != nil || img == nil {
					continue
				}
				if _, err := stdin.Write(img.Pix[:r.w*r.h*4]); err != nil {
					done <- err
					return
				}
			}
		}
	}()
	return nil
}

// finalizeSegmentLocked 收尾当前段：停 pump → SIGINT 优雅收尾（ffmpeg 写
// trailer，音轨输入随之终止）→ 校验段文件非空并入列。调用方持锁。
func (r *ScreenRecorder) finalizeSegmentLocked() error {
	stop, done, cmd := r.stop, r.done, r.cmd
	r.running = false
	close(stop)
	collectErr := <-done
	// SIGINT 优雅收尾；Windows 不支持 Signal 时回退关 stdin（视频 EOF）
	if sigErr := cmd.Process.Signal(os.Interrupt); sigErr != nil {
		_ = r.stdin.Close()
	}
	waited := make(chan struct{})
	go func() { _ = cmd.Wait(); close(waited) }()
	select {
	case <-waited:
	case <-time.After(15 * time.Second):
		_ = cmd.Process.Kill()
		<-waited
	}
	if collectErr != nil {
		return collectErr
	}
	st, err := os.Stat(r.segOutput(r.segIdx))
	if err != nil || st.Size() == 0 {
		return fmt.Errorf("录制段为空: %v / %s", err, r.stderr.String())
	}
	r.segPaths = append(r.segPaths, r.segOutput(r.segIdx))
	return nil
}

// Pause 暂停录制：收尾当前段（暂停区间不产生任何帧/音），可 Resume 续录。
func (r *ScreenRecorder) Pause() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.active {
		return errors.New("录屏未启动")
	}
	if r.paused {
		return errors.New("已处于暂停")
	}
	if err := r.finalizeSegmentLocked(); err != nil {
		return err
	}
	r.paused = true
	return nil
}

// Resume 继续录制：新起一段，最终 Stop 时与之前各段无损拼接。
func (r *ScreenRecorder) Resume() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if !r.active || !r.paused {
		return errors.New("当前未暂停")
	}
	r.segIdx++
	if err := r.startSegmentLocked(); err != nil {
		return err
	}
	r.paused = false
	return nil
}

// Paused 返回是否处于暂停（未启动时返回 false）。
func (r *ScreenRecorder) Paused() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.active && r.paused
}

// Stop 停止录制并合并所有分段，返回输出文件路径。
func (r *ScreenRecorder) Stop() (string, error) {
	r.mu.Lock()
	if !r.active {
		r.mu.Unlock()
		return "", errors.New("录屏未启动")
	}
	r.active = false
	r.mu.Unlock()
	if !r.Paused() {
		r.mu.Lock()
		err := r.finalizeSegmentLocked()
		r.mu.Unlock()
		if err != nil {
			return "", err
		}
	}
	return r.concatSegments()
}

// concatSegments 分段合并为最终产物：单段直接改名；多段 concat demuxer
// -c copy 无损拼接（各段同编码参数），失败时 MP4 兜底重编码。
func (r *ScreenRecorder) concatSegments() (string, error) {
	if len(r.segPaths) == 0 {
		return "", errors.New("无录制内容")
	}
	if len(r.segPaths) == 1 {
		if err := os.Rename(r.segPaths[0], r.cfg.Output); err != nil {
			return "", err
		}
		return r.cfg.Output, nil
	}
	list := r.cfg.Output + ".concat.txt"
	var b strings.Builder
	for _, p := range r.segPaths {
		b.WriteString("file '" + p + "'\n")
	}
	if err := os.WriteFile(list, []byte(b.String()), 0o644); err != nil {
		return "", err
	}
	args := []string{"-y", "-hide_banner", "-loglevel", "error",
		"-f", "concat", "-safe", "0", "-i", list}
	if r.cfg.Format != FormatGIF && r.cfg.Format != FormatWebP {
		args = append(args, "-c", "copy", "-movflags", "+faststart")
	} else {
		args = append(args, "-c", "copy")
	}
	args = append(args, r.cfg.Output)
	cmd := exec.Command(r.cfg.FFmpeg, args...)
	hideConsole(cmd)
	var stderr bytes.Buffer
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		// MP4 兜底：流拷贝失败（如时间戳异常）时重编码拼接
		if r.cfg.Format == FormatMP4 {
			args2 := []string{"-y", "-hide_banner", "-loglevel", "error",
				"-f", "concat", "-safe", "0", "-i", list}
			if ffmpegHasLibx264(r.cfg.FFmpeg) {
				args2 = append(args2, "-c:v", "libx264", "-preset", "ultrafast", "-pix_fmt", "yuv420p", "-c:a", "aac")
			} else {
				args2 = append(args2, "-c:v", "mpeg4", "-q:v", "5", "-pix_fmt", "yuv420p", "-c:a", "aac")
			}
			args2 = append(args2, "-movflags", "+faststart", r.cfg.Output)
			cmd2 := exec.Command(r.cfg.FFmpeg, args2...)
	hideConsole(cmd2)
			cmd2.Stderr = &stderr
			if err2 := cmd2.Run(); err2 != nil {
				return "", fmt.Errorf("分段合并失败: %v: %s", err2, stderr.String())
			}
		} else {
			return "", fmt.Errorf("分段合并失败: %v: %s", err, stderr.String())
		}
	}
	_ = os.Remove(list)
	for _, p := range r.segPaths {
		_ = os.Remove(p)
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
	hideConsole(probe)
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
	hideConsole(cmd)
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
	hideConsole(cmd)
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
	cmd := exec.Command(bin, ffmpegArgs(cfg, w, h, "", "")...)
	hideConsole(cmd)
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
