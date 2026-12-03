package rustbackend

import "testing"

// P1-3 回归：零值 Window（测试构造，handle=nil）的 IME API 必须安全 no-op，
// 不得因空 C handle 崩溃。真实焦点下发链路由 E2E 覆盖。
func TestIMEAPINilHandleNoop(t *testing.T) {
	var w Window
	w.SetIMEAllowed(true)
	w.SetIMEAllowed(false)
	w.SetIMECursorArea(10, 20, 8, 20)
}
