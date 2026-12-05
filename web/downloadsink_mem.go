//go:build !js || !wasm

package web

import (
	"bytes"
	"errors"
	"sync"

	gxdownload "github.com/robertpanvip/gox-core/runtime/download"
)

// streamSink 是 Web 落盘 sink 的内存镜像（native 构建）：供单测断言 sink 契约
// 被正确实现，无需真实浏览器/StreamSaver。语义与 js 版一致——顺序写、无断点、
// Commit/Abort 生命周期；js 版额外把字节推给 StreamSaver，这里累积到内存。
type streamSink struct {
	mu       sync.Mutex
	name     string
	total    int64
	prepared bool
	closed   bool
	aborted  bool
	buf      bytes.Buffer
}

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
	return s.buf.Write(p)
}

func (s *streamSink) LoadMeta() ([]byte, bool) { return nil, false }
func (s *streamSink) SaveMeta([]byte) error    { return nil }

func (s *streamSink) Commit() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.prepared || s.closed {
		return nil
	}
	s.closed = true
	return nil
}

func (s *streamSink) Abort() error {
	s.mu.Lock()
	defer s.mu.Unlock()
	if !s.prepared || s.closed {
		return nil
	}
	s.closed = true
	s.aborted = true
	s.buf.Reset()
	return nil
}

// baseName 取路径最后一段作为浏览器下载文件名（与 js 版同构）。
func baseName(path string) string {
	for i := len(path) - 1; i >= 0; i-- {
		if path[i] == '/' || path[i] == '\\' {
			return path[i+1:]
		}
	}
	return path
}

// ---- 测试观测面（native 专属）----

// sinkBytes 返回已写入的字节副本（供断言）。
func (s *streamSink) sinkBytes() []byte {
	s.mu.Lock()
	defer s.mu.Unlock()
	return append([]byte(nil), s.buf.Bytes()...)
}

// sinkState 返回 sink 生命周期状态（供断言）。
func (s *streamSink) sinkState() (name string, total int64, closed, aborted bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.name, s.total, s.closed, s.aborted
}
