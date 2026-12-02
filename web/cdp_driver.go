//go:build !js || !wasm

package gxweb

// cdp_driver.go：Web 后端浏览器 CDP 探针驱动（架构整改阶段 9）。
//
// 与 ProbeDriver（native memDriver，DOM 镜像、无像素、synthetic-tree）互补：
//   - 用真实 Chromium + CDP Page.captureScreenshot 抓**浏览器合成的真实像素**
//     （PNG + sha256），可做视觉断言/Golden Diff——不是 DOM 镜像计数、不伪造 PNG；
//   - Apply 走 CDP Input 域（page.mouse / page.keyboard），经过浏览器原生命中
//     测试 → 真实 DOM 事件 → wasm gxweb 回投场景树，声明 InputPath=native-translation；
//   - 二者共用同一份 GX 蓝图：Go 侧 memDriver 提供结构化树，浏览器 wasm 页面
//    提供真实像素与原生事件链路。
//
// 诚实边界：像素由浏览器合成（非 GX 后端光栅），RenderMode 仍为 dom-mirror；
// 原生输入依赖浏览器 CDP，非 OS 桌面窗口事件（无 IME/物理修饰键采集）。

import (
	"bufio"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"

	"github.com/robertpanvip/gox-core/runtime/probe"
)

// CDPProbeDriver 把浏览器 CDP 能力接入统一 probe 协议。
type CDPProbeDriver struct {
	*ProbeDriver
	mu          sync.Mutex
	cmd         *exec.Cmd
	stdin       io.WriteCloser
	stdout      *bufio.Reader
	srv         *http.Server
	baseURL     string
	viewportW   int
	viewportH   int
	opened      bool
	scriptPath  string
	e2eDir      string
	lastEvents  map[string]json.RawMessage
}

func NewCDPProbeDriver() *CDPProbeDriver {
	_, thisFile, _, _ := runtime.Caller(0)
	webDir := filepath.Dir(thisFile)
	return &CDPProbeDriver{
		ProbeDriver: NewProbeDriver(),
		scriptPath:  filepath.Join(webDir, "cdp", "cdp_probe.mjs"),
		e2eDir:      filepath.Join(webDir, "e2e"),
		viewportW:   800,
		viewportH:   600,
	}
}

func (p *CDPProbeDriver) Name() string { return "web-cdp" }

func (p *CDPProbeDriver) Capabilities() probe.Capabilities {
	c := p.ProbeDriver.Capabilities()
	c.Backend = "web-cdp"
	c.Screenshot = true
	c.Readback = true
	c.PixelReadback = true
	c.InputPath = "native-translation" // CDP Input 域经过浏览器原生命中测试
	c.Focus = true
	c.Notes = "真实 Chromium CDP：Page.captureScreenshot 像素回读 + Input 域原生事件链路（坐标→浏览器命中→DOM→wasm gxweb→场景树）"

	kept := make([]string, 0, len(c.Unsupported))
	for _, u := range c.Unsupported {
		if strings.HasPrefix(u, "pixel-readback:") || strings.HasPrefix(u, "native-input:") || strings.HasPrefix(u, "L3-visual:") {
			continue
		}
		kept = append(kept, u)
	}
	c.Unsupported = append(kept,
		"os-window-input: 输入源为 CDP Input 域，非 OS 桌面窗口事件（无 IME/物理修饰键采集）",
		"gx-raster: 像素由浏览器合成，非 GX 后端光栅（RenderMode 仍为 dom-mirror）",
	)
	return c
}

// CDPConfig 控制 CDP 会话（URL 为空时自动起本地 server 服务 e2e/ 目录）。
type CDPConfig struct {
	URL           string
	Width, Height int
}

// Open 启动 CDP 桥并加载页面。前置：必须先构造 wasm（e2e/run.sh 会生成 e2e.wasm）。
func (p *CDPProbeDriver) Open(cfg CDPConfig) error {
	// 生命周期方法（Open/Close）不与 Apply/Snapshot 并发；call() 自身加锁，故此处不持锁。
	if p.opened {
		return nil
	}
	if cfg.Width > 0 {
		p.viewportW = cfg.Width
	}
	if cfg.Height > 0 {
		p.viewportH = cfg.Height
	}

	url := cfg.URL
	if url == "" {
		srv, base, err := serveE2EDir(p.e2eDir)
		if err != nil {
			return fmt.Errorf("web cdp: 启动本地 wasm server: %w", err)
		}
		p.srv, p.baseURL = srv, base
		url = base
	}
	if _, err := os.Stat(filepath.Join(p.e2eDir, "e2e.wasm")); err != nil {
		return fmt.Errorf("web cdp: e2e.wasm 不存在（请先运行 e2e/run.sh 编译 wasm）: %w", err)
	}
	if _, err := os.Stat(p.scriptPath); err != nil {
		return fmt.Errorf("web cdp: CDP 桥脚本不存在: %w", err)
	}

	cmd := exec.Command("node", p.scriptPath)
	cmd.Env = append(os.Environ(), "NODE_PATH="+npmGlobalRoot())
	stdin, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		return err
	}
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		return fmt.Errorf("web cdp: 启动 node 桥失败: %w", err)
	}
	p.cmd, p.stdin, p.stdout = cmd, stdin, bufio.NewReader(stdout)
	p.opened = true

	resp, err := p.call(map[string]any{
		"cmd": "open", "url": url,
		"viewport": map[string]int{"width": p.viewportW, "height": p.viewportH},
	})
	if err != nil {
		_ = p.CloseBridge()
		return err
	}
	if ok, _ := resp["ok"].(bool); !ok {
		_ = p.CloseBridge()
		return fmt.Errorf("web cdp: open 失败: %v", resp["error"])
	}
	return nil
}

// call 向 CDP 桥发一条命令并读回一行 JSON 响应。
func (p *CDPProbeDriver) call(req map[string]any) (map[string]any, error) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if !p.opened || p.stdin == nil {
		return nil, fmt.Errorf("web cdp: 桥未启动")
	}
	line, err := json.Marshal(req)
	if err != nil {
		return nil, err
	}
	if _, err := p.stdin.Write(append(line, '\n')); err != nil {
		return nil, fmt.Errorf("web cdp: 写命令失败: %w", err)
	}
	respLine, err := p.stdout.ReadString('\n')
	if err != nil {
		return nil, fmt.Errorf("web cdp: 读响应失败: %w", err)
	}
	var resp map[string]any
	if err := json.Unmarshal([]byte(respLine), &resp); err != nil {
		return nil, fmt.Errorf("web cdp: 解析响应失败(%q): %w", respLine, err)
	}
	return resp, nil
}

// CDP截图：真实浏览器合成像素，写 PNG 并返回 sha256。
func (p *CDPProbeDriver) CaptureScreenshot(path string) (sha string, bytes int, err error) {
	resp, err := p.call(map[string]any{"cmd": "screenshot", "path": path})
	if err != nil {
		return "", 0, err
	}
	if ok, _ := resp["ok"].(bool); !ok {
		return "", 0, fmt.Errorf("web cdp: 截图失败: %v", resp["error"])
	}
	sha, _ = resp["sha256"].(string)
	n, _ := resp["bytes"].(float64)
	return sha, int(n), nil
}

// Apply 覆盖 ProbeDriver.Apply：CDP 原生输入优先，wait 类动作走本地。
func (p *CDPProbeDriver) Apply(a probe.Action) error {
	switch a.Kind {
	case "wait":
		if a.Ms > 0 {
			time.Sleep(time.Duration(a.Ms) * time.Millisecond)
		}
		return nil
	case "wait_idle":
		return nil
	case "click", "dblclick":
		cmd := "click"
		if a.Kind == "dblclick" {
			cmd = "dblclick"
		}
		resp, err := p.call(map[string]any{"cmd": cmd, "x": a.X, "y": a.Y})
		if err != nil {
			return err
		}
		if ok, _ := resp["ok"].(bool); !ok {
			return fmt.Errorf("web cdp: %s 失败: %v", cmd, resp["error"])
		}
		return nil
	case "key", "keydown", "keyup":
		resp, err := p.call(map[string]any{"cmd": "key", "key": a.Value})
		if err != nil {
			return err
		}
		if ok, _ := resp["ok"].(bool); !ok {
			return fmt.Errorf("web cdp: key 失败: %v", resp["error"])
		}
		return nil
	case "input", "change":
		sel := a.NodeID
		if sel == "" {
			sel = "[data-gx-id]"
		}
		resp, err := p.call(map[string]any{"cmd": "type", "selector": sel, "value": a.Value})
		if err != nil {
			return err
		}
		if ok, _ := resp["ok"].(bool); !ok {
			return fmt.Errorf("web cdp: type 失败: %v", resp["error"])
		}
		return nil
	default:
		// 非 CDP 动作（scroll/wheel/drag/hover）尚未接线，明确 UNSUPPORTED 错误。
		return fmt.Errorf("web cdp: 动作 %q 尚未接入 CDP 原生链路", a.Kind)
	}
}

// Events 读浏览器侧 window.__gxEvents（wasm handler 捕获的真实事件字段）。
func (p *CDPProbeDriver) Events() (map[string]json.RawMessage, error) {
	resp, err := p.call(map[string]any{"cmd": "events"})
	if err != nil {
		return nil, err
	}
	if ok, _ := resp["ok"].(bool); !ok {
		return nil, fmt.Errorf("web cdp: events 失败: %v", resp["error"])
	}
	raw, _ := json.Marshal(resp["events"])
	var out map[string]json.RawMessage
	if err := json.Unmarshal(raw, &out); err != nil {
		return nil, err
	}
	p.lastEvents = out
	return out, nil
}

// LoadApp 复用 Go 侧 memDriver 装载真实 GX 应用（结构化树观测面），再开 CDP 浏览器会话。
func (p *CDPProbeDriver) LoadApp(blueprint *probe.AppBlueprint, cfg probe.OffscreenConfig) error {
	if err := p.ProbeDriver.LoadApp(blueprint, cfg); err != nil {
		return err
	}
	return p.Open(CDPConfig{Width: cfg.Width, Height: cfg.Height})
}

// Snapshot 在请求截图时用 CDP 抓真实浏览器像素（覆盖 ProbeDriver 的"不支持截图"错误）。
func (p *CDPProbeDriver) Snapshot(opts probe.SnapshotOpts) (*probe.Snapshot, error) {
	snap, err := p.ProbeDriver.Snapshot(probe.SnapshotOpts{WithTree: opts.WithTree, PropsLimit: opts.PropsLimit})
	if err != nil {
		return nil, err
	}
	snap.Mode = probe.RenderModeDOMMirror
	snap.Backend = "web-cdp"
	if opts.Screenshot {
		path := opts.PNGPath
		if path == "" {
			path = fmt.Sprintf("web-cdp-%d.png", time.Now().UnixNano())
		}
		sha, n, err := p.CaptureScreenshot(path)
		if err != nil {
			snap.Error = fmt.Sprintf("CDP 截图失败: %v", err)
			return snap, err
		}
		if n <= 0 {
			return snap, fmt.Errorf("web cdp: 空截图")
		}
		snap.PNGPath, snap.PNGSha256 = path, sha
	}
	return snap, nil
}

// CloseBridge 关闭 CDP 桥进程与本地 server。
func (p *CDPProbeDriver) CloseBridge() error {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.stdin != nil {
		_, _ = p.callLocked(map[string]any{"cmd": "close"})
		_ = p.stdin.Close()
		p.stdin = nil
	}
	if p.cmd != nil {
		_ = p.cmd.Wait()
		p.cmd = nil
	}
	if p.srv != nil {
		_ = p.srv.Close()
		p.srv = nil
	}
	p.opened = false
	return nil
}

// callLocked 是 call 的无锁版本（仅供已持锁的 CloseBridge 调用）。
func (p *CDPProbeDriver) callLocked(req map[string]any) (map[string]any, error) {
	line, _ := json.Marshal(req)
	_, err := p.stdin.Write(append(line, '\n'))
	if err != nil {
		return nil, err
	}
	respLine, err := p.stdout.ReadString('\n')
	if err != nil {
		return nil, err
	}
	var resp map[string]any
	err = json.Unmarshal([]byte(respLine), &resp)
	return resp, err
}

// Close 释放 CDP 会话与 Go 侧 app 会话。
func (p *CDPProbeDriver) Close() error {
	_ = p.CloseBridge()
	return p.ProbeDriver.Close()
}

var (
	_ probe.Driver    = (*CDPProbeDriver)(nil)
	_ probe.AppDriver = (*CDPProbeDriver)(nil)
)

// serveE2EDir 在随机端口起本地 HTTP server 服务 e2e/ 目录（wasm + wasm_exec.js）。
func serveE2EDir(dir string) (*http.Server, string, error) {
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return nil, "", err
	}
	srv := &http.Server{Handler: http.FileServer(http.Dir(dir))}
	go func() { _ = srv.Serve(ln) }()
	return srv, fmt.Sprintf("http://%s/", ln.Addr().String()), nil
}

// npmGlobalRoot 取全局 node_modules 路径（playwright 通常全局安装）。
func npmGlobalRoot() string {
	out, err := exec.Command("npm", "root", "-g").Output()
	if err != nil {
		return ""
	}
	return strings.TrimSpace(string(out))
}

