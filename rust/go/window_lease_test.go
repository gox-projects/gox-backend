package rustbackend

// C ABI 句柄租约（P0 UAF）回归测试。
//
// 修复前：Present/Poll 取出 handle 后释放锁再调用 cgo，Close 可并发 destroy，
// 造成 Rust Backend use-after-free。修复后：租约写锁让 Close 等待在途 cgo 完成。

import (
	"sync"
	"testing"
	"time"
	"unsafe"

	app "github.com/robertpanvip/gox-core/runtime/app"
	scene "github.com/robertpanvip/gox-core/runtime/scene"
)

// TestCloseWaitsForInFlightPresent 验证 Close 不会在在途 Present 完成前 destroy。
// 这是 P0 UAF 的直接回归：若 Close 提前 destroy，Rust handle 会被释放而 Present
// 仍在使用，构成 use-after-free。
func TestCloseWaitsForInFlightPresent(t *testing.T) {
	var (
		drawStarted = make(chan struct{})
		drawRelease = make(chan struct{})
		destroyed   = make(chan struct{})
		once        sync.Once
	)

	w := &Window{
		handle: unsafeHandle(),
		cfg:    app.WindowConfig{Width: 100, Height: 100},
		drawFn: func(data []byte) int {
			once.Do(func() { close(drawStarted) })
			<-drawRelease // 模拟在途 cgo 阻塞
			return 0
		},
		closeBackendFn: func(_ unsafe.Pointer, _ bool) {
			close(destroyed)
		},
	}

	root := &scene.Node{Type: scene.NodeDiv, ID: 1}
	presentDone := make(chan error, 1)
	go func() {
		presentDone <- w.Present(&app.Frame{Root: root, Version: 1, FullSync: true})
	}()

	// 等 Present 进入 draw（此时它持有租约读锁）。
	select {
	case <-drawStarted:
	case <-time.After(2 * time.Second):
		t.Fatal("Present 未进入 draw")
	}

	// Close 在另一 goroutine 发起——它应阻塞在租约写锁上。
	closeDone := make(chan error, 1)
	go func() { closeDone <- w.Close() }()

	// 关键断言：draw 仍阻塞时，Close 不得完成、destroy 不得发生。
	select {
	case <-destroyed:
		t.Fatal("UAF: Present 仍在途时 Close 已 destroy handle")
	case <-closeDone:
		t.Fatal("UAF: Present 仍在途时 Close 已返回")
	case <-time.After(150 * time.Millisecond):
		// 期望：Close 正在等待租约
	}

	// 释放在途 Present，Close 应当随后完成 destroy。
	close(drawRelease)

	select {
	case err := <-presentDone:
		if err != nil {
			t.Fatalf("Present 失败: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Present 未能在 draw 释放后完成")
	}
	select {
	case <-destroyed:
	case <-time.After(2 * time.Second):
		t.Fatal("Present 完成后 Close 仍未 destroy")
	}
	select {
	case err := <-closeDone:
		if err != nil {
			t.Fatalf("Close 失败: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Close 未在 destroy 后返回")
	}
}

// TestPostCloseLeaseRejects 验证 Close 后新的租约获取被拒绝（幂等安全）。
func TestPostCloseLeaseRejects(t *testing.T) {
	w := &Window{
		handle:         unsafeHandle(),
		closeBackendFn: func(unsafe.Pointer, bool) {},
	}
	if err := w.Close(); err != nil {
		t.Fatal(err)
	}
	if _, ok := w.leaseHandle(); ok {
		t.Fatal("Close 后不应再能获取句柄租约")
	}
	// 第二次 Close 幂等。
	if err := w.Close(); err != nil {
		t.Fatalf("重复 Close 应幂等，got %v", err)
	}
}
