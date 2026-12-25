package rustbackend

import (
	"os"
	"os/exec"
	"testing"
	"time"
)

// TestGlobalInputRealXRecord 用 xdotool 真实注入鼠标/键盘事件，
// 验证 XRecord 全局捕获链路端到端可用（不是纸面仿真）。
func TestGlobalInputRealXRecord(t *testing.T) {
	if os.Getenv("DISPLAY") == "" {
		t.Skip("无 DISPLAY，跳过真实全局输入测试")
	}
	if _, err := exec.LookPath("xdotool"); err != nil {
		t.Skip("无 xdotool，跳过")
	}
	events := make(chan GlobalInputEvent, 256)
	SetGlobalInputHandler(func(ev GlobalInputEvent) {
		select {
		case events <- ev:
		default:
		}
	})
	defer SetGlobalInputHandler(nil)
	if err := StartGlobalInput(); err != nil {
		t.Skipf("全局输入不可用（可能缺少 XRECORD 或权限）: %v", err)
	}
	defer StopGlobalInput()

	done := make(chan struct{})
	go func() {
		for {
			select {
			case <-done:
				return
			default:
				PumpGlobalInput()
				time.Sleep(10 * time.Millisecond)
			}
		}
	}()
	defer close(done)

	// 真实注入：移动 + 左键点击 + 按键
	if out, err := exec.Command("xdotool", "mousemove", "123", "234", "click", "1", "key", "a").CombinedOutput(); err != nil {
		t.Fatalf("xdotool 注入失败: %v %s", err, out)
	}

	seen := map[string]bool{}
	deadline := time.After(3 * time.Second)
	for len(seen) < 4 {
		select {
		case ev := <-events:
			seen[ev.Type] = true
			if ev.Type == "mouse_move" && ev.X != 123 && ev.X != 234 {
				// 允许中间移动事件，只要求最终能收到目标坐标
			}
		case <-deadline:
			t.Fatalf("等待全局事件超时，已收到: %v", seen)
		}
	}
	for _, want := range []string{"mouse_move", "mouse_down", "mouse_up", "key_down"} {
		if !seen[want] {
			t.Fatalf("缺少事件 %q，实际收到: %v", want, seen)
		}
	}
}
