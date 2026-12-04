package rustbackend

// 平台能力杂项辅助：更新器、HTML 剪贴板、PNG 解码、保存对话框、
// 快捷键规范化、菜单序列化、事件分发。

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/png"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"

	"github.com/robertpanvip/gox-core/platform"
)

// ---- 更新器（HTTP 拉取 JSON 清单 → 下载 → 安装） ----

type nativeUpdater struct {
	mu      sync.Mutex
	baseURL string // 由 GX_UPDATE_URL 环境变量注入
}

func (u *nativeUpdater) endpoint() string {
	if u.baseURL != "" {
		return u.baseURL
	}
	return os.Getenv("GX_UPDATE_URL")
}

func (u *nativeUpdater) Check() (*platform.UpdateInfo, error) {
	base := u.endpoint()
	if base == "" {
		return nil, platform.ErrUnsupported
	}
	url := strings.TrimRight(base, "/") + "/latest.json"
	client := &http.Client{Timeout: 15 * time.Second}
	resp, err := client.Get(url)
	if err != nil {
		return nil, fmt.Errorf("rustbackend: 检查更新失败: %w", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("rustbackend: 更新清单 HTTP %d", resp.StatusCode)
	}
	var wire struct {
		Version     string `json:"version"`
		Title       string `json:"title"`
		Notes       string `json:"notes"`
		PublishedAt string `json:"publishedAt"`
		URL         string `json:"url"`
		Size        int64  `json:"size"`
	}
	if err := json.NewDecoder(resp.Body).Decode(&wire); err != nil {
		return nil, err
	}
	published, _ := time.Parse(time.RFC3339, wire.PublishedAt)
	return &platform.UpdateInfo{
		Version: wire.Version, Title: wire.Title, Notes: wire.Notes,
		PublishedAt: published, URL: wire.URL, Size: wire.Size,
	}, nil
}

func (u *nativeUpdater) Download(info platform.UpdateInfo, onProgress func(platform.UpdateProgress)) (string, error) {
	if info.URL == "" {
		return "", errors.New("rustbackend: 更新包 URL 为空")
	}
	client := &http.Client{Timeout: 5 * time.Minute}
	resp, err := client.Get(info.URL)
	if err != nil {
		return "", err
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return "", fmt.Errorf("rustbackend: 下载 HTTP %d", resp.StatusCode)
	}
	total := resp.ContentLength
	cacheDir, err := os.UserCacheDir()
	if err != nil {
		return "", err
	}
	dir := filepath.Join(cacheDir, "gox", "updates")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return "", err
	}
	name := filepath.Base(info.URL)
	if name == "" || name == "." || name == "/" {
		name = fmt.Sprintf("update-%s.bin", info.Version)
	}
	dst := filepath.Join(dir, name)
	out, err := os.Create(dst)
	if err != nil {
		return "", err
	}
	defer out.Close()

	if onProgress != nil {
		onProgress(platform.UpdateProgress{Stage: "downloading", Total: total, Percent: 0})
	}
	var written int64
	buf := make([]byte, 32*1024)
	for {
		n, rerr := resp.Body.Read(buf)
		if n > 0 {
			if _, werr := out.Write(buf[:n]); werr != nil {
				return "", werr
			}
			written += int64(n)
			if onProgress != nil {
				pct := float64(-1)
				if total > 0 {
					pct = float64(written) * 100 / float64(total)
				}
				onProgress(platform.UpdateProgress{Downloaded: written, Total: total, Percent: pct, Stage: "downloading"})
			}
		}
		if rerr == io.EOF {
			break
		}
		if rerr != nil {
			return "", rerr
		}
	}
	if onProgress != nil {
		onProgress(platform.UpdateProgress{Stage: "done", Downloaded: written, Total: total, Percent: 100})
	}
	return dst, nil
}

func (u *nativeUpdater) Install(path string) error {
	if path == "" {
		return errors.New("rustbackend: 安装包路径为空")
	}
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "windows":
		if strings.HasSuffix(strings.ToLower(path), ".msi") {
			cmd = exec.Command("msiexec", "/i", path, "/qb", "/norestart")
		} else {
			cmd = exec.Command(path)
		}
	case "darwin":
		if strings.HasSuffix(strings.ToLower(path), ".dmg") {
			cmd = exec.Command("open", path)
		} else {
			cmd = exec.Command("open", path)
		}
	case "linux":
		cmd = exec.Command("xdg-open", path)
	default:
		return platform.ErrUnsupported
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	go func() { _ = cmd.Wait() }()
	return nil
}

// ---- HTML 剪贴板（系统命令读写，格式：HTML + 纯文本回退） ----

func htmlClipboardRead() (string, string, error) {
	switch runtime.GOOS {
	case "darwin":
		html, err := exec.Command("osascript", "-e", "the clipboard as «class HTML»").Output()
		if err != nil {
			return "", "", platform.ErrUnsupported
		}
		plain, _ := ClipboardGet(), error(nil)
		return string(html), plain, nil
	case "linux":
		// xclip -selection clipboard -t text/html -o
		html, err := exec.Command("xclip", "-selection", "clipboard", "-t", "text/html", "-o").Output()
		if err != nil {
			return "", "", platform.ErrUnsupported
		}
		return string(html), ClipboardGet(), nil
	case "windows":
		out, err := exec.Command("powershell", "-NoProfile", "-Command", "Get-Clipboard -Format Text").Output()
		if err != nil {
			return "", "", platform.ErrUnsupported
		}
		return "", string(out), nil
	default:
		return "", "", platform.ErrUnsupported
	}
}

func htmlClipboardWrite(html, plain string) error {
	switch runtime.GOOS {
	case "linux":
		cmd := exec.Command("xclip", "-selection", "clipboard", "-t", "text/html")
		cmd.Stdin = strings.NewReader(html)
		if err := cmd.Start(); err != nil {
			return platform.ErrUnsupported
		}
		go func() { _ = cmd.Wait() }()
		return nil
	case "darwin":
		// macOS 通过 osascript 设置 HTML 需要 NSAttributedString，简化为写纯文本。
		return errors.New("rustbackend: macOS HTML 剪贴板暂用纯文本，请调 SetText")
	case "windows":
		return errors.New("rustbackend: Windows HTML 剪贴板暂用纯文本，请调 SetText")
	default:
		return platform.ErrUnsupported
	}
}

// ---- PNG 解码为 RGBA ----

func decodePNGToRGBA(pngBytes []byte) (rgba []byte, w, h int, err error) {
	img, err := png.Decode(bytes.NewReader(pngBytes))
	if err != nil {
		return nil, 0, 0, fmt.Errorf("rustbackend: PNG 解码失败: %w", err)
	}
	b := img.Bounds()
	w, h = b.Dx(), b.Dy()
	if w <= 0 || h <= 0 {
		return nil, 0, 0, errors.New("rustbackend: 非法图片尺寸")
	}
	// 统一转成 RGBA8888（图标 API 要求）。
	rgbaImg := image.NewRGBA(image.Rect(0, 0, w, h))
	for y := 0; y < h; y++ {
		for x := 0; x < w; x++ {
			rgbaImg.Set(x, y, img.At(b.Min.X+x, b.Min.Y+y))
		}
	}
	return rgbaImg.Pix, w, h, nil
}

// ---- 保存文件对话框 ----

func saveFileOS(opts platform.SaveOptions) (string, error) {
	switch runtime.GOOS {
	case "linux":
		args := []string{"--save-dialog"}
		if opts.Title != "" {
			args = append(args, "--title="+opts.Title)
		}
		if opts.DefaultName != "" {
			args = append(args, "--filename="+opts.DefaultName)
		}
		out, err := exec.Command("zenity", args...).Output()
		if err != nil {
			return "", err
		}
		return strings.TrimSpace(string(out)), nil
	case "darwin":
		script := fmt.Sprintf(`tell application "System Events" to set p to save file name %q`, opts.DefaultName)
		out, err := exec.Command("osascript", "-e", script).Output()
		if err != nil {
			return "", err
		}
		return strings.TrimSpace(string(out)), nil
	case "windows":
		ps := "Add-Type -AssemblyName System.Windows.Forms; " +
			"$d = New-Object System.Windows.Forms.SaveFileDialog; " +
			fmt.Sprintf("$d.FileName = %q; ", opts.DefaultName) +
			"if ($d.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { $d.FileName }"
		out, err := exec.Command("powershell", "-NoProfile", "-Command", ps).Output()
		if err != nil {
			return "", err
		}
		return strings.TrimSpace(string(out)), nil
	default:
		return "", platform.ErrUnsupported
	}
}

// ---- 快捷键规范化：统一成 Rust global-hotkey 期望的大小写与分隔符 ----

func normalizeAccelerator(acc string) string {
	acc = strings.TrimSpace(acc)
	acc = strings.ReplaceAll(acc, "-", "+")
	parts := strings.Split(acc, "+")
	for i, p := range parts {
		p = strings.TrimSpace(p)
		low := strings.ToLower(p)
		switch low {
		case "ctrl", "control":
			parts[i] = "ctrl"
		case "cmd", "command", "meta", "super":
			parts[i] = "meta"
		case "alt", "option":
			parts[i] = "alt"
		case "shift":
			parts[i] = "shift"
		default:
			// 主键统一小写（global-hotkey 大小写不敏感；Go handler map 用小写查找）。
			parts[i] = low
		}
	}
	return strings.Join(parts, "+")
}

// ---- 菜单序列化：MenuItem → JSON wire ----

type menuWire struct {
	ID          string     `json:"id"`
	Label       string     `json:"label"`
	Accelerator string     `json:"accelerator,omitempty"`
	Checked     bool       `json:"checked,omitempty"`
	Disabled    bool       `json:"disabled,omitempty"`
	Separator   bool       `json:"separator,omitempty"`
	Children    []menuWire `json:"children,omitempty"`
}

func menuItemsToWire(items []platform.MenuItem) []menuWire {
	out := make([]menuWire, 0, len(items))
	for _, it := range items {
		w := menuWire{
			ID: it.ID, Label: it.Label, Accelerator: it.Accelerator,
			Checked: it.Checked, Disabled: it.Disabled, Separator: it.Separator,
		}
		if len(it.Children) > 0 {
			w.Children = menuItemsToWire(it.Children)
		}
		out = append(out, w)
	}
	return out
}

// ---- 平台事件分发（快捷键 / 托盘 / 菜单点击） ----

var (
	hotkeyHandlersMu sync.RWMutex
	hotkeyHandlers   = map[string]func(){}
	trayClickHandler func()
	menuHandlersMu   sync.RWMutex
	menuHandlers     = map[string]func(){}
	eventCbInstalled sync.Once
)

func installPlatformEventCb() {
	eventCbInstalled.Do(installPlatformEventCbOnce)
}

func registerHotkeyHandler(acc string, fn func()) {
	hotkeyHandlersMu.Lock()
	hotkeyHandlers[strings.ToLower(acc)] = fn
	hotkeyHandlersMu.Unlock()
}
func unregisterHotkeyHandler(acc string) {
	hotkeyHandlersMu.Lock()
	delete(hotkeyHandlers, strings.ToLower(acc))
	hotkeyHandlersMu.Unlock()
}
func clearHotkeyHandlers() {
	hotkeyHandlersMu.Lock()
	hotkeyHandlers = map[string]func(){}
	hotkeyHandlersMu.Unlock()
}
func setTrayClickHandler(fn func()) { trayClickHandler = fn }

func installAppMenuHandlers(items []platform.MenuItem) {
	menuHandlersMu.Lock()
	defer menuHandlersMu.Unlock()
	for _, it := range items {
		installMenuHandlerRecursive(it)
	}
}
func installContextMenuHandlers(items []platform.MenuItem) {
	installAppMenuHandlers(items)
}
func installMenuHandlerRecursive(it platform.MenuItem) {
	if it.ID != "" && it.OnClick != nil {
		menuHandlers[it.ID] = it.OnClick
	}
	for _, c := range it.Children {
		installMenuHandlerRecursive(c)
	}
}

// dispatchPlatformEvent 由 goPlatformEventBridge 调用（cgo 回调线程内，就地 recover 已做）。
func dispatchPlatformEvent(jsonStr string) {
	var ev struct {
		Kind string `json:"kind"`
		ID   string `json:"id"`
		Acc  string `json:"acc"`
	}
	if err := json.Unmarshal([]byte(jsonStr), &ev); err != nil {
		return
	}

	switch ev.Kind {
	case "hotkey":
		// Rust 侧回传规范化后的 accelerator，直接精确查 handler（不依赖 map 迭代序）。
		if fn := lookupHotkey(ev.Acc); fn != nil {
			go fn()
		}
	case "tray_click":
		if fn := trayClickHandler; fn != nil {
			go fn()
		}
	case "menu":
		menuHandlersMu.RLock()
		fn := menuHandlers[ev.ID]
		menuHandlersMu.RUnlock()
		if fn != nil {
			go fn()
		}
	}
}

func lookupHotkey(k string) func() {
	hotkeyHandlersMu.RLock()
	defer hotkeyHandlersMu.RUnlock()
	return hotkeyHandlers[strings.ToLower(k)]
}
