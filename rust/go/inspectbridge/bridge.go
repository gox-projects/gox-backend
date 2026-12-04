// Package inspectbridge 提供运行中的应用与 gxinspect 检查器之间的本地调试桥。
//
// 设计原则（按需启用）：
//   - 普通打包/发布路径**零开销**：本包不被引用时没有任何监听、goroutine 或端口。
//   - 只有应用显式调用 Start（例如检测到 GX_INSPECT=1，或专用调试 demo）才启动。
//   - inspector 主动连接；连接断开即自动清除蒙层——"检查器关掉，蒙层消失"。
//
// 协议（TCP，127.0.0.1，JSON 行，每条以 \n 结尾）：
//
//	客户端 → 服务端：
//	  {"cmd":"ping"}                 探活
//	  {"cmd":"boxes"}                取全部节点盒（含 nid/x/y/w/h/kind/label）
//	  {"cmd":"select","node":"123"}  高亮节点（nid 字符串或旧 id）
//	  {"cmd":"clear"}                清除蒙层
//	  {"cmd":"logs","since":N}       拉取 seq > N 的日志（增量）
//	  {"cmd":"perf","limit":N}       拉取最近 N 帧性能采样（CPU 耗时/图元/FPS）
//	  {"cmd":"mem","limit":N}        拉取最近 N 个内存样本（RSS / 节点数 + Go 堆/GC）
//	  {"cmd":"repaint","on":true}    开关重绘闪烁（变化节点闪绿淡出，仅 GX_INSPECT=1）
//	  {"cmd":"props","node":"123"}   读节点生效属性（原始 + 编辑覆盖）
//	  {"cmd":"setprop","node":"123","key":"bg","value":"#f00"}  实时编辑节点属性
//	  {"cmd":"clearprop","node":"123","key":"bg"}  撤销单个属性编辑
//	  {"cmd":"clearallprops"}         撤销全部属性编辑（断连自动调用）
//	服务端 → 客户端：
//	  {"ok":true,...} / {"ok":false,"error":"..."}
//
// 日志：应用侧用 Log(level, msg) 写入环形缓冲；inspector 用 logs 命令增量拉取，
// 在 Console 面板显示。缓冲与连接无关，普通发布路径不引用本包则零开销。
//
// 调试观察（Start 时按需注入，Close 注销，零侵入业务代码）：
//   - 事件：Window.SetEventHook → click/pointer/key 结构化 JSON 进 Console（level=event）
//   - panic：app.SetGlobalFaultHandler（窗口 poll/task/go）+ SetBridgePanicHook
//     （cgo 回调内）→ 含堆栈的红色日志进 Console（level=error, src=panic）
//   - stdout/stderr 捕获 → 应用照常 print 即进 Console（见 capture.go）
//
// 发现机制：监听地址写入一个文件，gxinspect 通过 --agent <文件> 或默认扫描
// $XDG_RUNTIME_DIR/gox-inspect-*.addr / ~/.gox/inspect-*.addr 找到实例。
package inspectbridge

import (
	"bufio"
	"encoding/json"
	"fmt"
	"net"
	"os"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"time"

	rb "github.com/gox-projects/gox-backend/rust/go"
	"github.com/robertpanvip/gox-core/runtime/app"
)

// LogEntry 一条应用日志（供 inspector Console 拉取）。
type LogEntry struct {
	Seq   uint64 `json:"seq"`
	Level string `json:"level"`
	Msg   string `json:"msg"`
	Src   string `json:"src"`
	Time  string `json:"time"`
}

const maxLogEntries = 500

var (
	logMu    sync.Mutex
	logBuf   []LogEntry
	logSeq   uint64
)

// Log 记录一条应用日志。level 建议 log/info/warn/error/debug。
// 应用需要在调试模式下（如 GX_INSPECT=1）调用；普通发布路径不引用本包则无开销。
func Log(level, msg string) { LogSrc(level, msg, "app") }

// LogSrc 同 Log，可指定来源标签（inspector 里显示）。
func LogSrc(level, msg, src string) {
	if level == "" {
		level = "log"
	}
	if src == "" {
		src = "app"
	}
	logMu.Lock()
	defer logMu.Unlock()
	logSeq++
	logBuf = append(logBuf, LogEntry{
		Seq: logSeq, Level: level, Msg: msg, Src: src,
		Time: time.Now().Format("15:04:05.000"),
	})
	if len(logBuf) > maxLogEntries {
		logBuf = logBuf[len(logBuf)-maxLogEntries:]
	}
}

// logsSince 返回 seq > since 的全部日志（最多 500 条缓冲内）。
func logsSince(since uint64) []LogEntry {
	logMu.Lock()
	defer logMu.Unlock()
	out := make([]LogEntry, 0, len(logBuf))
	for _, e := range logBuf {
		if e.Seq > since {
			out = append(out, e)
		}
	}
	return out
}

// Options 控制调试桥行为。
type Options struct {
	// Addr 监听地址，默认 "127.0.0.1:0"（随机端口）。
	Addr string
	// AddrFile 发现文件路径；为空则自动选择（XDG_RUNTIME_DIR 或 ~/.gox）。
	AddrFile string
	// AutoClearOnDisconnect 连接断开时清除该连接设过的蒙层，默认 true。
	AutoClearOnDisconnect bool
	// CaptureStdout 是否接管 stdout/stderr 使应用直接 print 的内容进 Console，默认 true。
	// 关闭它可避免把启动横幅等无关输出混入日志。
	CaptureStdout bool
	// NoCaptureStdout 显式关闭 stdout 捕获（优先级高于 CaptureStdout）。
	NoCaptureStdout bool
	// NoWatchEvents 关闭事件监控（click/pointer/key → Console）。默认开启；
	// 高频 pointer_move 会刷屏时可用它关闭。
	NoWatchEvents bool
	// NoWatchPanics 关闭 panic 捕获（窗口故障/cgo 回调 → Console）。默认开启。
	NoWatchPanics bool
}

// Server 是运行中的调试桥实例。
type Server struct {
	ln       net.Listener
	addrFile string
	win      *rb.Window
	opts     Options
	capture  *Capture

	mu       sync.Mutex
	closed   bool
	wg       sync.WaitGroup
	owner    net.Conn // 当前持有选择权的连接（后来者抢占）

	// 调试钩子是否已由本实例注入（Close 时据此注销，避免误清别人的钩子）。
	eventHooked bool
	panicHooked bool
}

// Start 在指定窗口上启动调试桥。返回 Server 与监听地址。
// 调用方应在应用退出前调用 Close。
func Start(win *rb.Window, opts Options) (*Server, string, error) {
	if win == nil {
		return nil, "", fmt.Errorf("inspectbridge: window 为空")
	}
	if opts.Addr == "" {
		opts.Addr = "127.0.0.1:0"
	}
	// 默认开启断连自动清蒙层（inspector 关掉→蒙层消失）。
	// 注意 bool 零值是 false，必须显式置 true，否则该语义失效。
	opts.AutoClearOnDisconnect = true
	if opts.AddrFile == "" {
		p, err := defaultAddrFile()
		if err != nil {
			return nil, "", err
		}
		opts.AddrFile = p
	}
	ln, err := net.Listen("tcp", opts.Addr)
	if err != nil {
		return nil, "", fmt.Errorf("inspectbridge: 监听失败: %w", err)
	}
	addr := ln.Addr().String()
	if err := writeAddrFile(opts.AddrFile, addr); err != nil {
		ln.Close()
		return nil, "", err
	}
	s := &Server{ln: ln, addrFile: opts.AddrFile, win: win, opts: opts}
	// 默认接管 stdout/stderr：应用照常 fmt.Println 即可进 inspector Console。
	// 捕获必须在返回前开启，这样调用方随后打印的启动信息也能被记录。
	if !opts.NoCaptureStdout {
		s.capture = startCapture()
	}

	// ---- 调试观察钩子：默认开启，把事件/panic 旁路进 Console ----
	if !opts.NoWatchEvents {
		// 高频 pointer_move/measured 不记录，避免刷屏；其余事件结构化 JSON，
		// 前端 Console 的 JSON 树可直接展开。
		win.SetEventHook(func(kind, nodeID, event string, x, y float32) {
			switch kind {
			case "pointer_move", "measured", "pointer_enter", "pointer_leave":
				return
			}
			msg, _ := json.Marshal(map[string]any{
				"event": kind,
				"node":  nodeID,
				"value": event,
				"x":     round1(x),
				"y":     round1(y),
			})
			LogSrc("event", string(msg), "event")
		})
		s.eventHooked = true
	}
	if !opts.NoWatchPanics {
		// 窗口级 panic（poll/task/go）：含堆栈。app 已 recover 隔离，这里只旁路观察。
		app.SetGlobalFaultHandler(func(f app.Fault) {
			detail := fmt.Sprintf("%v", f.Panic)
			LogSrc("error", fmt.Sprintf("PANIC [%s/%s] %s\n%s", f.Phase, f.Backend, detail, f.Stack), "panic")
		})
		// cgo 回调内 panic：穿越 cgo 边界是 fatal，必须在回调内 recover 后上报。
		rb.SetBridgePanicHook(func(phase string, r any, stack []byte) {
			LogSrc("error", fmt.Sprintf("PANIC [%s] %v\n%s", phase, r, string(stack)), "panic")
		})
		s.panicHooked = true
	}

	s.wg.Add(1)
	go s.acceptLoop()
	return s, addr, nil
}

// round1 保留一位小数，避免事件坐标出现浮点长尾。
func round1(v float32) float32 {
	return float32(int(v*10+0.5)) / 10
}

func (s *Server) acceptLoop() {
	defer s.wg.Done()
	for {
		conn, err := s.ln.Accept()
		if err != nil {
			s.mu.Lock()
			closed := s.closed
			s.mu.Unlock()
			if closed {
				return
			}
			continue
		}
		s.wg.Add(1)
		go s.serveConn(conn)
	}
}

func (s *Server) serveConn(conn net.Conn) {
	defer s.wg.Done()
	defer conn.Close()
	scanner := bufio.NewScanner(conn)
	selected := false
	flashOn := false
	propsEdited := false
	for scanner.Scan() {
		line := strings.TrimSpace(scanner.Text())
		if line == "" {
			continue
		}
		var req struct {
			Cmd   string `json:"cmd"`
			Node  string `json:"node"`
			Key   string `json:"key"`
			Value string `json:"value"`
			Since uint64 `json:"since"`
			Limit uint32 `json:"limit"`
			On    bool   `json:"on"`
		}
		if err := json.Unmarshal([]byte(line), &req); err != nil {
			s.reply(conn, map[string]any{"ok": false, "error": "bad json: " + err.Error()})
			continue
		}
		switch req.Cmd {
		case "ping":
			s.mu.Lock()
			s.owner = conn
			s.mu.Unlock()
			s.reply(conn, map[string]any{"ok": true, "backend": "rust", "version": rb.Version()})

		case "boxes":
			s.mu.Lock()
			s.owner = conn
			s.mu.Unlock()
			s.reply(conn, map[string]any{"ok": true, "boxes": s.win.DebugAllBoxes()})

		case "select":
			if req.Node == "" {
				s.reply(conn, map[string]any{"ok": false, "error": "node 为空"})
				continue
			}
			s.mu.Lock()
			s.owner = conn
			s.mu.Unlock()
			ok := s.win.SetInspector(req.Node)
			selected = ok
				s.reply(conn, map[string]any{"ok": ok, "node": req.Node})

		case "clear":
			s.win.ClearInspector()
			selected = false
			s.reply(conn, map[string]any{"ok": true})

		case "logs":
			// 增量拉取日志，不改变 owner / 蒙层状态。
			s.reply(conn, map[string]any{"ok": true, "logs": logsSince(req.Since)})

		case "perf":
			// 性能采样快照（不改变 owner / 蒙层）。limit 默认 120 帧。
			// Rust 侧仅 GX_INSPECT=1 时采集，未启用时返回 enabled:false。
			limit := req.Limit
			if limit == 0 {
				limit = 120
			}
			raw := s.win.DebugPerf(limit)
			if raw == "" {
				s.reply(conn, map[string]any{"ok": true, "enabled": false, "frames": []any{}})
				continue
			}
			var perf map[string]any
			if json.Unmarshal([]byte(raw), &perf) != nil {
				s.reply(conn, map[string]any{"ok": false, "error": "bad perf json"})
				continue
			}
			s.reply(conn, perf)

		case "mem":
			// 内存采样快照（不改变 owner / 蒙层）。limit 默认 120 样本。
			// Rust 侧提供 RSS / 场景树节点数环形缓冲；Go 侧补 runtime.MemStats。
			// 仅 GX_INSPECT=1 时 Rust 侧采样；Go MemStats 始终可读（查询时才 STW 一次）。
			limit := req.Limit
			if limit == 0 {
				limit = 120
			}
			raw := s.win.DebugMem(limit)
			if raw == "" {
				s.reply(conn, map[string]any{"ok": true, "enabled": false, "samples": []any{}})
				continue
			}
			var mem map[string]any
			if json.Unmarshal([]byte(raw), &mem) != nil {
				s.reply(conn, map[string]any{"ok": false, "error": "bad mem json"})
				continue
			}
			// 合并 Go runtime 堆/GC 快照。ReadMemStats 会短暂 STW，但仅在 inspector
			// 拉取内存面板时按查询触发（~1s 一次），发布路径零调用。
			mem["go"] = goMemStats()
			s.reply(conn, mem)

		case "repaint":
			// 重绘闪烁开关：不改变 owner / 蒙层；断开连接时自动关闭避免常驻重绘。
			ok := s.win.SetRepaintFlash(req.On)
			flashOn = ok && req.On
			s.reply(conn, map[string]any{"ok": true, "on": flashOn})

		case "props":
			// 读节点生效属性（原始 + 编辑覆盖），不改变 owner / 蒙层。
			if req.Node == "" {
				s.reply(conn, map[string]any{"ok": false, "error": "node 为空"})
				continue
			}
			raw := s.win.NodeProps(req.Node)
			var props map[string]any
			if json.Unmarshal([]byte(raw), &props) != nil {
				s.reply(conn, map[string]any{"ok": false, "error": "bad props json"})
				continue
			}
			s.reply(conn, map[string]any{"ok": true, "node": req.Node, "props": props})

		case "setprop":
			// 实时编辑节点属性：覆盖值每帧打到临时树，立即重绘生效。
			if req.Node == "" || req.Key == "" {
				s.reply(conn, map[string]any{"ok": false, "error": "node/key 为空"})
				continue
			}
			ok := s.win.SetNodeProp(req.Node, req.Key, req.Value)
			if ok {
				propsEdited = true
			}
			s.reply(conn, map[string]any{"ok": ok, "node": req.Node, "key": req.Key, "value": req.Value})

		case "clearprop":
			if req.Node == "" || req.Key == "" {
				s.reply(conn, map[string]any{"ok": false, "error": "node/key 为空"})
				continue
			}
			ok := s.win.ClearNodeProp(req.Node, req.Key)
			s.reply(conn, map[string]any{"ok": ok, "node": req.Node, "key": req.Key})

		case "clearallprops":
			s.win.ClearAllNodeProps()
			propsEdited = false
			s.reply(conn, map[string]any{"ok": true})

		default:
			s.reply(conn, map[string]any{"ok": false, "error": "unknown cmd: " + req.Cmd})
		}
	}
	// 连接断开：若本连接设过蒙层则清除（检查器关掉→蒙层消失）。
	if selected && s.opts.AutoClearOnDisconnect {
		s.mu.Lock()
		isOwner := s.owner == conn
		s.mu.Unlock()
		if isOwner {
			s.win.ClearInspector()
		}
	}
	// 本连接开过重绘闪烁则关闭，避免检查器关掉后残留常驻重绘。
	if flashOn {
		s.win.SetRepaintFlash(false)
	}
	// 本连接做过属性编辑则全部撤销，恢复应用原值。
	if propsEdited {
		s.win.ClearAllNodeProps()
	}
}

func (s *Server) reply(conn net.Conn, v map[string]any) {
	b, err := json.Marshal(v)
	if err != nil {
		return
	}
	conn.Write(append(b, '\n'))
}

// Close 停止调试桥、删除发现文件、清除蒙层。
func (s *Server) Close() error {
	s.mu.Lock()
	if s.closed {
		s.mu.Unlock()
		return nil
	}
	s.closed = true
	s.mu.Unlock()
	s.win.ClearInspector()
	// 注销调试观察钩子，避免关闭后残留全局状态。
	if s.eventHooked {
		s.win.SetEventHook(nil)
		s.eventHooked = false
	}
	if s.panicHooked {
		app.SetGlobalFaultHandler(nil)
		rb.SetBridgePanicHook(nil)
		s.panicHooked = false
	}
	_ = os.Remove(s.addrFile)
	err := s.ln.Close()
	s.wg.Wait()
	if s.capture != nil {
		s.capture.stop() // 恢复 stdout/stderr，排空残余输出
	}
	return err
}

// AddrFile 返回发现文件路径，供 inspector 读取。
func (s *Server) AddrFile() string { return s.addrFile }

// defaultAddrFile 生成默认发现文件路径。
func defaultAddrFile() (string, error) {
	pid := strconv.Itoa(os.Getpid())
	if d := os.Getenv("XDG_RUNTIME_DIR"); d != "" {
		return filepath.Join(d, fmt.Sprintf("gox-inspect-%s.addr", pid)), nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", fmt.Errorf("inspectbridge: 无法定位用户目录: %w", err)
	}
	d := filepath.Join(home, ".gox")
	if err := os.MkdirAll(d, 0o700); err != nil {
		return "", fmt.Errorf("inspectbridge: 创建 %s 失败: %w", d, err)
	}
	return filepath.Join(d, fmt.Sprintf("inspect-%s.addr", pid)), nil
}

func writeAddrFile(path, addr string) error {
	if err := os.WriteFile(path, []byte(addr+"\n"), 0o600); err != nil {
		return fmt.Errorf("inspectbridge: 写发现文件失败: %w", err)
	}
	return nil
}

// Discover 扫描默认位置，返回所有可用实例的 (pid, addr)。供 gxinspect 发现。
func Discover() []Discovered {
	var out []Discovered
	scan := func(d string) {
		entries, err := os.ReadDir(d)
		if err != nil {
			return
		}
		for _, e := range entries {
			name := e.Name()
			if !strings.HasPrefix(name, "gox-inspect-") && !strings.HasPrefix(name, "inspect-") {
				continue
			}
			if !strings.HasSuffix(name, ".addr") {
				continue
			}
			b, err := os.ReadFile(filepath.Join(d, name))
			if err != nil {
				continue
			}
			addr := strings.TrimSpace(string(b))
			if addr == "" {
				continue
			}
			pidStr := strings.TrimSuffix(strings.TrimPrefix(name, "gox-inspect-"), ".addr")
			pidStr = strings.TrimSuffix(strings.TrimPrefix(pidStr, "inspect-"), ".addr")
			pid, _ := strconv.Atoi(pidStr)
			out = append(out, Discovered{PID: pid, Addr: addr, File: filepath.Join(d, name)})
		}
	}
	if d := os.Getenv("XDG_RUNTIME_DIR"); d != "" {
		scan(d)
	}
	if home, err := os.UserHomeDir(); err == nil {
		scan(filepath.Join(home, ".gox"))
	}
	return out
}

// Discovered 描述一个被发现的运行实例。
type Discovered struct {
	PID  int
	Addr string
	File string
}

// goMemStats 读取 Go runtime 堆/GC 快照（单位 MB，按需查询才调用）。
// 与 Rust 侧 RSS 互补：RSS 是进程常驻物理内存，Go heap 是 Go 托管堆。
func goMemStats() map[string]any {
	var ms runtime.MemStats
	runtime.ReadMemStats(&ms)
	const mb = 1024.0 * 1024.0
	return map[string]any{
		"heap_alloc_mb": round2(float64(ms.HeapAlloc) / mb),
		"heap_sys_mb":   round2(float64(ms.HeapSys) / mb),
		"heap_idle_mb":  round2(float64(ms.HeapIdle) / mb),
		"heap_inuse_mb": round2(float64(ms.HeapInuse) / mb),
		"stack_mb":      round2(float64(ms.StackInuse) / mb),
		"sys_mb":        round2(float64(ms.Sys) / mb),
		"num_gc":        ms.NumGC,
		"total_alloc_mb": round2(float64(ms.TotalAlloc) / mb),
		"goroutines":    runtime.NumGoroutine(),
	}
}

func round2(v float64) float64 {
	return float64(int64(v*100+0.5)) / 100.0
}
