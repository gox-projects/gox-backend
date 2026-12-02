package rustbackend

// native_input_driver_test.go：验证 Backend-Integration 级原生输入链路。
// 纯结构测试正常跑；真实 GPU 链路测试用 e2e_gpu tag 隔离（避免无 GPU 环境误报）。

import (
	"strings"
	"testing"

	"github.com/robertpanvip/gox-core/runtime/probe"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
	Signal "github.com/robertpanvip/gox-core/runtime/signal"
)

func TestNativeInputCapabilities(t *testing.T) {
	c := NewNativeInputDriver().Capabilities()
	if c.InputPath != "native-translation" {
		t.Fatalf("NativeInputDriver 应声明 native-translation，实际 %q", c.InputPath)
	}
	if !c.AppLoading || !c.Offscreen || !c.GPU {
		t.Fatalf("应声明 AppLoading/Offscreen/GPU: %+v", c)
	}
	if c.Focus != true {
		t.Fatal("原生链路应支持 focus（点击输入框）")
	}
	joined := strings.Join(c.Unsupported, "|")
	if strings.Contains(joined, "native-input:") {
		t.Fatal("原生驱动不应再声明 native-input 为 unsupported（它已实现）")
	}
	if !strings.Contains(joined, "os-window-input") {
		t.Fatalf("应诚实声明输入源非 OS 窗口: %v", c.Unsupported)
	}
	// 对照：原 GPU 驱动仍是 synthetic-tree（不冒充）。
	base := NewGPUProbeDriver().Capabilities()
	if base.InputPath != "synthetic-tree" {
		t.Fatalf("原 GPU 驱动应保持 synthetic-tree，实际 %q", base.InputPath)
	}
}

// nativeCounterBlueprint 构造一个带 signal 的计数器：点击 data-action=inc 后文本从 count=0 变 count=1。
func nativeCounterBlueprint() *probe.AppBlueprint {
	count := Signal.New(0)
	return &probe.AppBlueprint{
		Name: "native-counter", Title: "Native Counter", Width: 320, Height: 240, Kind: "gx",
		Build: func() any {
			return gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
				{Code: gxscene.OpElem, Arg: "div"},
				{Code: gxscene.OpAttr, Key: "gx-name", Arg: "root"},
				{Code: gxscene.OpAttr, Key: "width", Arg: "320"},
				{Code: gxscene.OpAttr, Key: "height", Arg: "240"},
				{Code: gxscene.OpElem, Arg: "button"},
				{Code: gxscene.OpAttr, Key: "data-action", Arg: "inc"},
				{Code: gxscene.OpAttr, Key: "width", Arg: "120"},
				{Code: gxscene.OpAttr, Key: "height", Arg: "60"},
				{Code: gxscene.OpEvent, Key: "onClick", Slot: 0},
				{Code: gxscene.OpChildText, Arg: "加一"},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpElem, Arg: "span"},
				{Code: gxscene.OpAttr, Key: "gx-name", Arg: "count"},
				{Code: gxscene.OpDynChild, Slot: 1},
				{Code: gxscene.OpClose},
				{Code: gxscene.OpClose},
			}, N: 2},
				func() any { return gxscene.Handler(func(gxscene.EventContext) { count(count() + 1) }) },
				func() any { return "count=" + nativeItoa(count()) },
			)
		},
	}
}

func nativeItoa(n int) string {
	if n == 0 {
		return "0"
	}
	var b [20]byte
	i := len(b)
	for n > 0 {
		i--
		b[i] = byte('0' + n%10)
		n /= 10
	}
	return string(b[i:])
}

