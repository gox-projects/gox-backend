//go:build e2e_gpu

package rustbackend

import (
	"testing"

	gxapp "github.com/robertpanvip/gox-core/runtime/app"
)

// P1-3 E2E：真实窗口下按焦点开关 IME + 下发候选框锚点，必须无崩溃、无 panic。
// 运行：xvfb-run -a go test -tags e2e_gpu -run TestIMECursorE2E ./...
func TestIMECursorE2E(t *testing.T) {
	b := NewBackend()
	w, err := b.NewWindow(gxapp.WindowConfig{Title: "ime-e2e", Width: 400, Height: 300})
	if err != nil || w == nil {
		t.Fatalf("NewWindow: err=%v win=%v", err, w)
	}
	win, ok := w.(*Window)
	if !ok {
		t.Fatalf("期望 *Window，got %T", w)
	}
	defer win.Close()

	// 默认 IME 关闭（建窗不再无条件 set_ime_allowed(true)）。
	// 依次开关 + 下发 caret 矩形（物理像素），每次都必须安全返回。
	win.SetIMEAllowed(false)
	win.SetIMEAllowed(true)
	win.SetIMECursorArea(120, 200, 8, 22)
	win.SetIMECursorArea(180, 240, 9, 24)
	win.SetIMEAllowed(false)

	// 泵一轮事件循环：确认 IME 状态变更未破坏 winit 窗口（无 panic/abort）。
	win.Poll()
}
