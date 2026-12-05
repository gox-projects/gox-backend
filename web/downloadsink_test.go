//go:build !js || !wasm

package web

import (
	"bytes"
	"errors"
	"net/http"
	"net/http/httptest"
	"os"
	"strconv"
	"testing"
	"time"

	app "github.com/robertpanvip/gox-core/runtime/app"
	gxdownload "github.com/robertpanvip/gox-core/runtime/download"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// TestStreamSinkContract 验证 Web sink 实现 download.Sink 的落盘契约：
// 顺序写、WriteAt 被拒、Commit/Abort 生命周期、基名提取。
func TestStreamSinkContract(t *testing.T) {
	s := newStreamSink().(*streamSink)
	if s.Mode() != gxdownload.SinkSequential {
		t.Fatalf("Mode=%v 应为 SinkSequential", s.Mode())
	}
	if err := s.Prepare("/downloads/setups/app.zip", 1234); err != nil {
		t.Fatal(err)
	}
	if s.Name() != "/downloads/setups/app.zip" {
		t.Fatalf("Name=%q", s.Name())
	}
	if _, err := s.WriteAt([]byte("x"), 0); !errors.Is(err, gxdownload.ErrNoRandomWrite) {
		t.Fatalf("WriteAt 应返回 ErrNoRandomWrite, got %v", err)
	}
	data := []byte("hello stream saver")
	if n, err := s.Write(data); err != nil || n != len(data) {
		t.Fatalf("Write: n=%d err=%v", n, err)
	}
	if !bytes.Equal(s.sinkBytes(), data) {
		t.Fatalf("落盘内容错: %q", s.sinkBytes())
	}
	if err := s.Commit(); err != nil {
		t.Fatal(err)
	}
	name, total, closed, aborted := s.sinkState()
	if name == "" || total != 1234 || !closed || aborted {
		t.Fatalf("state: name=%q total=%d closed=%v aborted=%v", name, total, closed, aborted)
	}
	// Commit 后写入应失败。
	if _, err := s.Write([]byte("after")); err == nil {
		t.Fatal("Commit 后 Write 应失败")
	}
}

func TestStreamSinkAbort(t *testing.T) {
	s := newStreamSink().(*streamSink)
	_ = s.Prepare("x.bin", 10)
	_, _ = s.Write([]byte("partial"))
	if err := s.Abort(); err != nil {
		t.Fatal(err)
	}
	_, _, closed, aborted := s.sinkState()
	if !closed || !aborted {
		t.Fatalf("Abort 后 closed=%v aborted=%v", closed, aborted)
	}
	if len(s.sinkBytes()) != 0 {
		t.Fatalf("Abort 应丢弃缓冲，got %q", s.sinkBytes())
	}
}

func TestBaseName(t *testing.T) {
	cases := map[string]string{
		"/tmp/dir/file.zip":  "file.zip",
		"C:\\dl\\setup.exe":  "setup.exe",
		"plain.bin":          "plain.bin",
		"/a/b/":              "",
	}
	for in, want := range cases {
		if got := baseName(in); got != want {
			t.Fatalf("baseName(%q)=%q want %q", in, got, want)
		}
	}
}

// TestWindowIsSinkProvider 验证 Web Window 实现 app.DownloadSinkProvider 可选能力。
func TestWindowIsSinkProvider(t *testing.T) {
	w := NewWithDriver(newMemDriver())
	var p app.DownloadSinkProvider = w
	s := p.NewDownloadSink()
	if s == nil || s.Mode() != gxdownload.SinkSequential {
		t.Fatal("Window.NewDownloadSink 应返回顺序 sink")
	}
	// 两次调用产出独立实例。
	s2 := p.NewDownloadSink()
	if s == s2 {
		t.Fatal("两次调用应产出独立 sink")
	}
}

// TestWindowNewDownloadManager 验证便捷方法返回的 manager 已接管本窗口落盘能力：
// 用它启动的任务走 Web sink（内存镜像），而非默认文件落盘。
func TestWindowNewDownloadManager(t *testing.T) {
	data := []byte("via convenience manager")
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Length", strconv.Itoa(len(data)))
		if r.Method == http.MethodHead {
			w.WriteHeader(http.StatusOK)
			return
		}
		_, _ = w.Write(data)
	}))
	defer srv.Close()

	w := NewWithDriver(newMemDriver())
	mgr := w.NewDownloadManager(nil)
	defer mgr.Close()

	id := scene.NodeID(9)
	mgr.Configure(id, gxdownload.Options{URL: srv.URL, Dest: "conv.bin", Threads: 4})
	if !mgr.DownloadControl(id, gxdownload.ActionStart) {
		t.Fatal("Start 应 true")
	}
	deadline := time.Now().Add(2 * time.Second)
	for time.Now().Before(deadline) {
		st, ok := mgr.DownloadState(id)
		if ok && st.State == gxdownload.StateDone {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	st, _ := mgr.DownloadState(id)
	if st.State != gxdownload.StateDone {
		t.Fatalf("状态=%s", st.State)
	}
	// 未产生本地文件（走的是 Web sink）。
	if _, err := os.Stat("conv.bin"); err == nil {
		t.Fatal("便捷 manager 应走 Web sink，不应落本地文件")
	}
}

// TestWebDownloadEndToEnd 验证端到端：DownloadManager 注入 Web Window 的 sink
// provider 后，任务走顺序流落盘（内存镜像），状态回到 done，事件回投正常。
func TestWebDownloadEndToEnd(t *testing.T) {
	data := make([]byte, 1024*50)
	for i := range data {
		data[i] = byte(i % 251)
	}
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Accept-Ranges", "bytes")
		if r.Method == http.MethodHead {
			w.Header().Set("Content-Length", strconv.Itoa(len(data)))
			w.WriteHeader(http.StatusOK)
			return
		}
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write(data)
	}))
	defer srv.Close()

	w := NewWithDriver(newMemDriver())

	// 捕获 provider 产出的 sink（端到端断言落盘内容）。
	// 用一个工厂包装：既走 Window 能力，又保留 sink 引用。
	var gotSink *streamSink
	factory := func() gxdownload.Sink {
		s := w.NewDownloadSink().(*streamSink)
		gotSink = s
		return s
	}

	events := map[string]int{}
	mgr := app.NewDownloadManager(func(id scene.NodeID, name string, d map[string]any) { events[name]++ })
	mgr.SetSinkFactory(factory)
	defer mgr.Close()

	id := scene.NodeID(5)
	mgr.Configure(id, gxdownload.Options{URL: srv.URL, Dest: "demo.bin", Threads: 8})
	if !mgr.DownloadControl(id, gxdownload.ActionStart) {
		t.Fatal("Start 应 true")
	}
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		st, ok := mgr.DownloadState(id)
		if ok && st.State == gxdownload.StateDone {
			break
		}
		time.Sleep(10 * time.Millisecond)
	}
	st, _ := mgr.DownloadState(id)
	if st.State != gxdownload.StateDone {
		t.Fatalf("状态=%s", st.State)
	}
	if gotSink == nil || !bytes.Equal(gotSink.sinkBytes(), data) {
		t.Fatal("Web sink 落盘内容不一致")
	}
	if events["onDownloadProgress"] == 0 {
		t.Fatal("应回投进度事件")
	}
}
