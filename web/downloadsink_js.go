//go:build js && wasm

package web

import (
	"errors"
	"sync"
	"syscall/js"

	gxdownload "github.com/robertpanvip/gox-core/runtime/download"
)

// streamSink 是 Web 端的落盘 sink：把下载字节流直接写进浏览器下载器。
//
// 实现 download.Sink（SinkSequential）。浏览器 wasm 是单线程事件循环，不能
// 同步等待 JS Promise（会死锁），故 Write 采用同步入队策略：连续调用
// writer.write(Uint8Array)，由 WritableStream 自身保证写入顺序与完整性；
// Commit 调 writer.close()。若页面未引入 StreamSaver，退化为 Blob 累积 +
// <a download> 点击触发下载（小文件可用，大文件占用内存）。
type streamSink struct {
	mu       sync.Mutex
	name     string
	total    int64
	prepared bool
	closed   bool

	// StreamSaver 路径
	useStream bool
	writer    js.Value // WritableStreamDefaultWriter

	// Blob fallback 路径
	chunks [][]byte
}

// noopCatch 吞掉 write/close/abort Promise 的 rejection（用户取消下载等）。
// 包级单例长期保活，避免被 GC 后回调失效。
var noopCatch = js.FuncOf(func(this js.Value, args []js.Value) any { return nil })

// newStreamSink 返回 Web 落盘 sink（每次下载一个独立实例）。
func newStreamSink() gxdownload.Sink { return &streamSink{} }

func (s *streamSink) Mode() gxdownload.SinkMode { return gxdownload.SinkSequential }
func (s *streamSink) Name() string {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.name
}

func (s *streamSink) Prepare(dest string, total int64) error {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.name = dest
	s.total = total

	// 文件名：只取 basename，避免把路径分隔符带进浏览器下载文件名。
	fileName := baseName(dest)

	// 探测全局 streamSaver。
	ss := js.Global().Get("streamSaver")
	if ss.Truthy() && ss.Get("createWriteStream").Truthy() {
		stream := ss.Call("createWriteStream", fileName, map[string]any{"size": total})
		if stream.Truthy() && stream.Get("getWriter").Truthy() {
			writer := stream.Call("getWriter")
			if writer.Truthy() {
				s.writer = writer
				s.useStream = true
				s.prepared = true
				return nil
			}
		}
	}

	// Fallback：无 StreamSaver，用 Blob 累积。
	s.useStream = false
	s.chunks = nil
	s.prepared = true
	return nil
}

func (s *streamSink) WriteAt(p []byte, off int64) (int, error) {
	return 0, gxdownload.ErrNoRandomWrite
}

func (s *streamSink) Write(p []byte) (int, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.prepared || s.closed {
		return 0, errors.New("gx/download: web sink 未 Prepare 或已关闭")
	}
	if len(p) == 0 {
		return 0, nil
	}
	if s.useStream {
		// 同步入队：Uint8Array 必须复制字节（js.CopyBytesToJS 写入新建的 Uint8Array）。
		arr := js.Global().Get("Uint8Array").New(len(p))
		js.CopyBytesToJS(arr, p)
		promise := s.writer.Call("write", arr)
		// 吞掉可能的 rejection（如用户取消下载），避免未捕获 Promise 异常。
		if promise.Truthy() && promise.Type() == js.TypeObject {
			promise.Call("catch", noopCatch)
		}
		return len(p), nil
	}
	// Blob fallback：拷贝一份（调用方 buf 会复用）。
	cp := make([]byte, len(p))
	copy(cp, p)
	s.chunks = append(s.chunks, cp)
	return len(p), nil
}

func (s *streamSink) LoadMeta() ([]byte, bool) { return nil, false } // 浏览器无断点续传
func (s *streamSink) SaveMeta([]byte) error    { return nil }

func (s *streamSink) Commit() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.prepared || s.closed {
		return nil
	}
	s.closed = true
	if s.useStream {
		promise := s.writer.Call("close")
		if promise.Truthy() && promise.Type() == js.TypeObject {
			promise.Call("catch", noopCatch)
		}
		return nil
	}
	// Blob fallback：合并 chunks → Blob → objectURL → <a download>.click()。
	parts := make([]js.Value, 0, len(s.chunks))
	for _, c := range s.chunks {
		arr := js.Global().Get("Uint8Array").New(len(c))
		js.CopyBytesToJS(arr, c)
		parts = append(parts, arr)
	}
	blob := js.Global().Get("Blob").New(parts)
	url := js.Global().Get("URL").Call("createObjectURL", blob)
	a := js.Global().Get("document").Call("createElement", "a")
	a.Set("href", url)
	a.Set("download", baseName(s.name))
	a.Call("click")
	// 延迟释放 objectURL，给浏览器时间发起下载。js.Func 必须保活到回调触发，
	// 否则被 GC 后回调失效——挂到包级列表持有引用。
	revoke := js.FuncOf(func(this js.Value, args []js.Value) any {
		js.Global().Get("URL").Call("revokeObjectURL", url)
		return nil
	})
	keepAliveFuncs = append(keepAliveFuncs, revoke)
	js.Global().Call("setTimeout", revoke, 60_000)
	return nil
}

// keepAliveFuncs 保活延迟回调（setTimeout 的 js.Func 在触发前不能被 GC）。
var keepAliveFuncs []js.Func

func (s *streamSink) Abort() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.prepared || s.closed {
		return nil
	}
	s.closed = true
	if s.useStream {
		promise := s.writer.Call("abort", "download canceled")
		if promise.Truthy() && promise.Type() == js.TypeObject {
			promise.Call("catch", noopCatch)
		}
	}
	s.chunks = nil
	return nil
}

// baseName 取路径最后一段作为浏览器下载文件名。
func baseName(path string) string {
	for i := len(path) - 1; i >= 0; i-- {
		if path[i] == '/' || path[i] == '\\' {
			return path[i+1:]
		}
	}
	return path
}
