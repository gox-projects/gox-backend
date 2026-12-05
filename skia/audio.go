package skia

// audio 原语（ffmpeg 子进程播放）：后端读取 audio 节点的 src，spawn ffmpeg
// 解码音频直出平台设备。与 video 同构的进程管理 + 状态查询，但无帧产出。
// 缺 ffmpeg 时发 error 事件，安全降级。

import (
	"os/exec"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"time"

	scene "github.com/robertpanvip/gox-core/runtime/scene"
	gxaudio "github.com/robertpanvip/gox-core/runtime/audio"
)

// audioEvent 播放器回传事件。
type audioEvent struct {
	NodeID string
	Kind   string // audiostate / audiometa / audiotime
	Text   string
}

// audioManager 进程级管理器：key(nodeID|playbackID|seek|src|volume|rate|loop|muted) → 播放器。
type audioManager struct {
	mu      sync.Mutex
	streams map[string]*audioDecoder
	byNode  map[scene.NodeID]string
	onEvent func(audioEvent)
}

var audios = &audioManager{
	streams: make(map[string]*audioDecoder),
	byNode:  make(map[scene.NodeID]string),
}

// SetAudioEventHandler 注册 audio 事件回调，传 nil 清空。
func SetAudioEventHandler(fn func(nodeID, kind, text string)) {
	audios.mu.Lock()
	audios.onEvent = nil
	if fn != nil {
		audios.onEvent = func(e audioEvent) { fn(e.NodeID, e.Kind, e.Text) }
	}
	audios.mu.Unlock()
}

// syncFromTree 遍历场景树，为每个 audio 节点确保播放器；清理消失节点。由 paint 调用。
func (m *audioManager) syncFromTree(root *scene.Node) {
	m.mu.Lock()
	defer m.mu.Unlock()
	seen := make(map[scene.NodeID]bool)
	var walk func(*scene.Node)
	walk = func(n *scene.Node) {
		if n == nil {
			return
		}
		if strings.EqualFold(n.Kind, gxaudio.Kind) && n.ID != scene.NoNode {
			seen[n.ID] = true
			src := audioProp(n.Props, gxaudio.PropSrc)
			pbid := audioProp(n.Props, gxaudio.PropPlaybackID)
			seek := audioProp(n.Props, gxaudio.PropSeekTo)
			vol := audioProp(n.Props, gxaudio.PropVolume)
			rate := audioProp(n.Props, gxaudio.PropRate)
			loop := audioBool(n.Props, gxaudio.PropLoop)
			muted := audioBool(n.Props, gxaudio.PropMuted)
			key := strings.Join([]string{n.ID.String(), pbid, seek, src, vol, rate,
				gxaudio.BoolProp(loop), gxaudio.BoolProp(muted)}, "|")
			if m.byNode[n.ID] != key {
				if oldKey, ok := m.byNode[n.ID]; ok {
					if old := m.streams[oldKey]; old != nil {
						old.stop()
						delete(m.streams, oldKey)
					}
				}
				m.byNode[n.ID] = key
				playing := audioBool(n.Props, gxaudio.PropPlaying)
				autoplay := audioBool(n.Props, gxaudio.PropAutoplay) || playing
				seekSec, _ := strconv.ParseFloat(seek, 64)
				dec := newAudioDecoder(n.ID.String(), src, autoplay, loop, muted,
					seekSec, parseVolume(vol), parseRate(rate), m.onEvent)
				if !autoplay {
					dec.setPaused(true)
				}
				m.streams[key] = dec
			} else if dec := m.streams[key]; dec != nil {
				if v, ok := n.Props[gxaudio.PropPlaying]; ok {
					dec.setPaused(v != "true" && v != true)
				}
			}
		}
		for _, c := range n.Children {
			walk(c)
		}
	}
	walk(root)
	for id, key := range m.byNode {
		if !seen[id] {
			if dec := m.streams[key]; dec != nil {
				dec.stop()
			}
			delete(m.streams, key)
			delete(m.byNode, id)
		}
	}
}

func (m *audioManager) stateFor(id scene.NodeID) (scene.AudioState, bool) {
	m.mu.Lock()
	key, ok := m.byNode[id]
	var dec *audioDecoder
	if ok {
		dec = m.streams[key]
	}
	m.mu.Unlock()
	if dec == nil {
		return scene.AudioState{}, false
	}
	return dec.state(), true
}

// AudioState 实现 app.AudioStater。
func (w *Window) AudioState(id scene.NodeID) (scene.AudioState, bool) {
	return audios.stateFor(id)
}

// audioDecoder 单个音频播放器。
type audioDecoder struct {
	nodeID   string
	src      string
	mu       sync.Mutex
	cmd      *exec.Cmd
	paused   bool
	stopped  bool
	ended    bool
	duration float64
	volume   float64
	rate     float64
	seekBase float64
	startAt  time.Time
	onEvent  func(audioEvent)
}

func newAudioDecoder(nodeID, src string, autoplay, loop, muted bool, seek float64,
	volume, rate float64, onEvent func(audioEvent)) *audioDecoder {
	d := &audioDecoder{
		nodeID: nodeID, src: src, volume: volume, rate: rate, seekBase: seek, onEvent: onEvent,
		paused: !autoplay,
	}
	d.duration = probeAudioDuration(src)
	d.emit("audiometa", gxaudio.EncodeMeta(gxaudio.Meta{Duration: d.duration}))
	if d.src == "" || ffmpegPath() == "" {
		d.emit("audiostate", gxaudio.StateError)
		return d
	}
	d.start(loop, muted, seek)
	return d
}

// platformOutput 返回 (format, device)。
func platformOutput() (string, string) {
	switch runtime.GOOS {
	case "linux":
		return "pulse", "default"
	case "darwin":
		return "coreaudio", "default"
	case "windows":
		return "wasapi", "default"
	}
	return "null", "-"
}

func (d *audioDecoder) start(loop, muted bool, seek float64) {
	d.mu.Lock()
	defer d.mu.Unlock()
	bin := ffmpegPath()
	if bin == "" {
		return
	}
	args := []string{"-hide_banner", "-loglevel", "error", "-nostdin", "-y"}
	if loop {
		args = append(args, "-stream_loop", "-1")
	}
	if seek > 0 {
		args = append(args, "-ss", strconv.FormatFloat(seek, 'f', -1, 64))
	}
	args = append(args, "-i", d.src)
	if muted {
		args = append(args, "-an")
	} else {
		var filters []string
		if (d.volume-1) > 1e-9 || (1-d.volume) > 1e-9 {
			filters = append(filters, "volume="+strconv.FormatFloat(d.volume, 'f', 3, 64))
		}
		if d.rate > 2 {
			filters = append(filters, "atempo=2.0", "atempo="+strconv.FormatFloat(d.rate/2, 'f', 3, 64))
		} else if d.rate < 0.5 {
			filters = append(filters, "atempo=0.5", "atempo="+strconv.FormatFloat(d.rate*2, 'f', 3, 64))
		} else if (d.rate-1) > 1e-9 || (1-d.rate) > 1e-9 {
			filters = append(filters, "atempo="+strconv.FormatFloat(d.rate, 'f', 3, 64))
		}
		if len(filters) > 0 {
			args = append(args, "-af", strings.Join(filters, ","))
		}
	}
	fmtOut, dev := platformOutput()
	args = append(args, "-f", fmtOut, dev)
	d.cmd = exec.Command(bin, args...)
	d.cmd.Stdin = nil
	d.cmd.Stdout = nil
	d.cmd.Stderr = nil
	if err := d.cmd.Start(); err != nil {
		d.emit("audiostate", gxaudio.StateError)
		return
	}
	d.ended = false
	d.startAt = time.Now()
	state := gxaudio.StatePlaying
	if d.paused {
		state = gxaudio.StatePaused
	}
	d.emit("audiostate", state)
	// 轮询结束 / 时间事件。
	go func(cmd *exec.Cmd, nodeID string) {
		ticker := time.NewTicker(100 * time.Millisecond)
		defer ticker.Stop()
		last := time.Now()
		for range ticker.C {
			if cmd.ProcessState != nil && cmd.ProcessState.Exited() {
				d.mu.Lock()
				d.ended = true
				d.mu.Unlock()
				d.emit("audiostate", gxaudio.StateEnded)
				return
			}
			if time.Since(last) >= 250*time.Millisecond {
				last = time.Now()
				d.mu.Lock()
				cur := d.currentTimeLocked()
				d.mu.Unlock()
				d.emit("audiotime", strconv.FormatFloat(cur, 'f', 2, 64))
			}
		}
	}(d.cmd, d.nodeID)
}

func (d *audioDecoder) currentTimeLocked() float64 {
	if d.paused || d.startAt.IsZero() {
		return d.seekBase
	}
	return d.seekBase + time.Since(d.startAt).Seconds()*d.rate
}

func (d *audioDecoder) state() scene.AudioState {
	d.mu.Lock()
	defer d.mu.Unlock()
	return scene.AudioState{
		CurrentTime:  d.currentTimeLocked(),
		Duration:     d.duration,
		Volume:       d.volume,
		PlaybackRate: d.rate,
		Paused:       d.paused,
		Ended:        d.ended,
	}
}

func (d *audioDecoder) setPaused(paused bool) {
	d.mu.Lock()
	if d.paused == paused {
		d.mu.Unlock()
		return
	}
	if paused {
		d.seekBase = d.currentTimeLocked()
		if d.cmd != nil && d.cmd.Process != nil {
			_ = d.cmd.Process.Kill()
			_ = d.cmd.Wait()
		}
		d.startAt = time.Time{}
	} else {
		// 从 seekBase 恢复。
		d.mu.Unlock()
		d.start(false, false, d.seekBase)
		d.mu.Lock()
	}
	d.paused = paused
	state := gxaudio.StatePaused
	if !paused {
		state = gxaudio.StatePlaying
	}
	d.mu.Unlock()
	d.emit("audiostate", state)
}

func (d *audioDecoder) stop() {
	d.mu.Lock()
	d.stopped = true
	if d.cmd != nil && d.cmd.Process != nil {
		_ = d.cmd.Process.Kill()
		_ = d.cmd.Wait()
	}
	d.mu.Unlock()
}

func (d *audioDecoder) emit(kind, text string) {
	fn := func(audioEvent) {}
	audios.mu.Lock()
	if audios.onEvent != nil {
		fn = audios.onEvent
	}
	audios.mu.Unlock()
	fn(audioEvent{NodeID: d.nodeID, Kind: kind, Text: text})
}

func probeAudioDuration(src string) float64 {
	bin := ffmpegPath()
	if bin == "" || src == "" {
		return 0
	}
	probe := strings.Replace(bin, "ffmpeg", "ffprobe", 1)
	out, err := exec.Command(probe, "-v", "error", "-show_entries",
		"format=duration", "-of", "default=nw=1:nk=1", src).Output()
	if err != nil {
		return 0
	}
	d, _ := strconv.ParseFloat(strings.TrimSpace(string(out)), 64)
	return d
}

func audioProp(m map[string]any, k string) string {
	if m == nil {
		return ""
	}
	return gxaudio.NumString(m[k])
}

func audioBool(m map[string]any, k string) bool {
	if m == nil {
		return false
	}
	switch x := m[k].(type) {
	case bool:
		return x
	case string:
		return x == "true" || x == "1"
	}
	return false
}

func parseVolume(s string) float64 {
	if strings.TrimSpace(s) == "" {
		return 1
	}
	v, err := strconv.ParseFloat(s, 64)
	if err != nil {
		return 1
	}
	if v < 0 {
		return 0
	}
	if v > 1 {
		return 1
	}
	return v
}

func parseRate(s string) float64 {
	r, _ := strconv.ParseFloat(s, 64)
	if strings.TrimSpace(s) == "" || r <= 0 {
		return 1
	}
	return r
}
