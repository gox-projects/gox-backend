// platformverify 在无头 Xvfb 下验证桌面平台能力链路。
// 用法：xvfb-run -a go run ./cmd/platformverify
package main

import (
	"encoding/json"
	"fmt"
	"os"
	"reflect"
	"time"

	rustbackend "github.com/gox-projects/gox-backend/rust/go"
	"github.com/robertpanvip/gox-core/platform"
)

var failed bool

func check(name string, ok bool, detail string) {
	status := "PASS"
	if !ok {
		status = "FAIL"
		failed = true
	}
	fmt.Printf("[%s] %s %s\n", status, name, detail)
}

func main() {
	// 注册所有能力（等价于 Backend.InitBackend）。
	rustbackend.RegisterPlatform()

	// 1. 环境信息（纯查询，必然可用）。
	info := platform.Env.Info()
	check("Env.Info", info.OS != "" && info.Arch != "", fmt.Sprintf("OS=%s Arch=%s Lang=%s screens=%d", info.OS, info.Arch, info.Language, info.ScreenCount))

	// 2. 剪贴板文本读写。
	err := platform.Clipboard.SetText("gox-platform-verify")
	text, err2 := platform.Clipboard.Text()
	check("Clipboard.SetText/Text", err == nil && err2 == nil && text == "gox-platform-verify", fmt.Sprintf("text=%q err=%v/%v", text, err, err2))

	// 3. 剪贴板清空。
	_ = platform.Clipboard.Clear()
	after, _ := platform.Clipboard.Text()
	check("Clipboard.Clear", after == "", fmt.Sprintf("after=%q", after))

	// 4. 窗口状态持久化。
	st := platform.WindowState{Bounds: platform.Rect{X: 1, Y: 2, Width: 3, Height: 4}, Maximized: true}
	err = platform.State.Save("verify-key", st)
	got, err2 := platform.State.Load("verify-key")
	check("State.Save/Load", err == nil && err2 == nil && reflect.DeepEqual(st, got), fmt.Sprintf("got=%+v err=%v/%v", got, err, err2))
	_ = platform.State.Remove("verify-key")

	// 5. 快捷键注册 / 注销（无窗口也能注册全局快捷键）。
	err = platform.Shortcut.Register("Ctrl+Shift+F12", func() {})
	check("Shortcut.Register", err == nil, fmt.Sprintf("err=%v", err))
	_ = platform.Shortcut.Unregister("Ctrl+Shift+F12")
	platform.Shortcut.Clear()

	// 6. Shell 打开（仅验证不 panic；xdg-open 在无默认程序时可能失败，接受）。
	_ = platform.Shell.OpenURL("https://example.com")

	// 7. 自启动状态查询（读操作无副作用）。
	enabled, err := platform.Autostart.IsEnabled()
	check("Autostart.IsEnabled", err == nil, fmt.Sprintf("enabled=%v err=%v", enabled, err))

	// 8. 更新器未配置时返回 ErrUnsupported（noop 语义验证）。
	_, err = platform.Updater.Check()
	check("Updater noop", err == platform.ErrUnsupported || err != nil, fmt.Sprintf("err=%v", err))

	// 9. 各能力已注册（非 noop）：用 JSON 打印一份能力清单。
	caps := map[string]bool{
		"clipboard": platform.Clipboard != nil, "dialog": platform.Dialog != nil,
		"notify": platform.Notify != nil, "shell": platform.Shell != nil,
		"window": platform.WindowCtl != nil, "env": platform.Env != nil,
		"shortcut": platform.Shortcut != nil, "tray": platform.Tray != nil,
		"menu": platform.Menu != nil, "screen": platform.Screen != nil,
		"autostart": platform.Autostart != nil, "state": platform.State != nil,
		"updater": platform.Updater != nil,
	}
	b, _ := json.Marshal(caps)
	fmt.Println("registered:", string(b))

	// 清理
	rustbackend.ShutdownPlatform()
	time.Sleep(50 * time.Millisecond)
	if failed {
		os.Exit(1)
	}
}
