package rustbackend

// 全局鼠标/键盘输入流 Go 侧封装（PixPin 的框选、取色放大镜、Win+拖动贴图等）。
// 回调在 PumpGlobalInput 的调用线程派发，宿主主循环定期调用即可。

/*
#include <stdlib.h>
extern int  gx_global_input_start();
extern void gx_global_input_stop();
extern int  gx_global_input_pump();
*/
import "C"

import (
	"encoding/json"
	"sync"
)

// GlobalInputEvent 为全局输入事件（JSON 与 Rust 侧对齐）。
type GlobalInputEvent struct {
	Type   string `json:"type"` // mouse_move / mouse_down / mouse_up / wheel / key_down / key_up
	X      int    `json:"x"`
	Y      int    `json:"y"`
	Button int    `json:"button"`
	Delta  int    `json:"delta"`
	Code   int    `json:"code"`
	Key    string `json:"key"`
	Time   uint64 `json:"time"`
}

var (
	globalInputMu      sync.RWMutex
	globalInputHandler func(GlobalInputEvent)
	globalInputOnce    sync.Once
)

func dispatchGlobalInputEvent(s string) {
	var ev GlobalInputEvent
	if err := json.Unmarshal([]byte(s), &ev); err != nil {
		return
	}
	globalInputMu.RLock()
	fn := globalInputHandler
	globalInputMu.RUnlock()
	if fn != nil {
		fn(ev)
	}
}

// SetGlobalInputHandler 注册全局输入回调（nil 注销）。首次调用会安装 cgo 跳板。
func SetGlobalInputHandler(fn func(GlobalInputEvent)) {
	globalInputOnce.Do(installGlobalInputEventCbOnce)
	globalInputMu.Lock()
	globalInputHandler = fn
	globalInputMu.Unlock()
}

// StartGlobalInput 启动全局捕获（需要平台授权：macOS 辅助功能 / Windows 无需额外授权）。
func StartGlobalInput() error {
	globalInputOnce.Do(installGlobalInputEventCbOnce)
	if C.gx_global_input_start() != 0 {
		return errGlobalInputStart
	}
	return nil
}

// StopGlobalInput 停止全局捕获并清空队列。
func StopGlobalInput() { C.gx_global_input_stop() }

// PumpGlobalInput 泵一轮事件（宿主主循环调用，回调在本线程派发）。
func PumpGlobalInput() { C.gx_global_input_pump() }

type globalInputError string

func (e globalInputError) Error() string { return string(e) }

const errGlobalInputStart = globalInputError("gx_global_input_start 失败（无显示服务或缺少权限）")
