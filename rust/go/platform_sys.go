package rustbackend

// 进程应用型平台能力：通知、Shell、自启动、状态持久化、更新器、环境查询。
// 全部走系统命令 / 标准库，零新增静态库依赖。失败返回 error，不 panic。

import (
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"

	"github.com/robertpanvip/gox-core/platform"
	"github.com/robertpanvip/gox-core/widgets"
)

// psStringExpr 生成一个 PowerShell 字符串表达式，其值等于 s。
//
// 安全要点（评审 P0 命令注入修复）：动态内容不以字面量进入脚本源码，而是
// UTF-8→Base64 后在 PS 内用 [Convert]::FromBase64String 解码。Go 的 %q 用反斜杠
// 转义、与 PowerShell 的反引号转义规则不兼容，含引号/反引号/$()/分号的字符串
// 用 %q 拼接可突破边界执行额外命令。Base64 方案对任意输入都安全。
func psStringExpr(s string) string {
	encoded := base64.StdEncoding.EncodeToString([]byte(s))
	return "[Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('" + encoded + "'))"
}

// ---- 通知 ----

type nativeNotify struct{}

func (nativeNotify) Send(n platform.Notification) error {
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "linux":
		args := []string{"--summary", n.Title, "--body", n.Body}
		if n.IconPath != "" {
			args = append(args, "--icon", n.IconPath)
		}
		if !n.Sound {
			args = append(args, "--hint=int:sound-name:")
		}
		cmd = exec.Command("notify-send", args...)
	case "darwin":
		// 动态内容经 argv 传给 AppleScript，绝不拼进脚本源码——%q 的 Go 转义
		// 与 AppleScript 转义规则不同，含引号内容会突破字符串边界。
		cmd = exec.Command("osascript",
			"-e", "on run argv",
			"-e", "display notification (item 1 of argv) with title (item 2 of argv)",
			"-e", "end run",
			"--", n.Body, n.Title)
	case "windows":
		// PowerShell 系统通知（Win10+ Toast，通过 Windows.UI.Notifications）。
		script := windowsToastPS(n.Title, n.Body)
		cmd = exec.Command("powershell", "-NoProfile", "-Command", script)
	default:
		return platform.ErrUnsupported
	}
	out, err := cmd.CombinedOutput()
	if err != nil {
		return fmt.Errorf("rustbackend: 通知发送失败: %w (%s)", err, strings.TrimSpace(string(out)))
	}
	return nil
}

func windowsToastPS(title, body string) string {
	// 评审 P0：title/body 用 Base64 表达式注入，不再用 %q 拼字面量。
	return `[void][Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime];` +
		`$t=[Windows.UI.Notifications.ToastNotificationManager]::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02);` +
		`$x=$t.GetElementsByTagName("text");$x.Item(0).AppendChild($t.CreateTextNode(` + psStringExpr(title) + `))|Out-Null;` +
		`$x.Item(1).AppendChild($t.CreateTextNode(` + psStringExpr(body) + `))|Out-Null;` +
		`$n=[Windows.UI.Notifications.ToastNotification]::new($t);` +
		`[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier("Gox").Show($n);`
}

// ---- Shell 打开 ----

type nativeShell struct{}

func (nativeShell) OpenURL(url string) error     { return openWithOS(url) }
func (nativeShell) OpenFile(path string) error   { return openWithOS(path) }
func (nativeShell) OpenFolder(path string) error { return openWithOS(path) }

func openWithOS(target string) error {
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "linux":
		cmd = exec.Command("xdg-open", target)
	case "darwin":
		cmd = exec.Command("open", target)
	case "windows":
		cmd = exec.Command("rundll32", "url.dll,FileProtocolHandler", target)
	default:
		return platform.ErrUnsupported
	}
	if err := cmd.Start(); err != nil {
		return fmt.Errorf("rustbackend: 打开失败: %w", err)
	}
	// 不 Wait：打开外部程序后立即返回（避免阻塞 UI 线程）。
	go func() { _ = cmd.Wait() }()
	return nil
}

// ---- 自启动 ----

type nativeAutostart struct{}

func (nativeAutostart) Enable(opts platform.AutostartOptions) error {
	if opts.Identifier == "" {
		opts.Identifier = "com.gox.app"
	}
	switch runtime.GOOS {
	case "linux":
		dir, err := xdgConfigDir()
		if err != nil {
			return err
		}
		autostartDir := filepath.Join(dir, "autostart")
		if err := os.MkdirAll(autostartDir, 0o755); err != nil {
			return err
		}
		exe, err := os.Executable()
		if err != nil {
			return err
		}
		desktop := fmt.Sprintf("[Desktop Entry]\nType=Application\nName=%s\nExec=%q %s\nNoDisplay=true\n",
			opts.Identifier, exe, strings.Join(opts.Arguments, " "))
		return os.WriteFile(filepath.Join(autostartDir, opts.Identifier+".desktop"), []byte(desktop), 0o644)
	case "darwin":
		// macOS 用 LaunchAgent plist。
		home, err := os.UserHomeDir()
		if err != nil {
			return err
		}
		dir := filepath.Join(home, "Library", "LaunchAgents")
		if err := os.MkdirAll(dir, 0o755); err != nil {
			return err
		}
		exe, err := os.Executable()
		if err != nil {
			return err
		}
		args := append([]string{exe}, opts.Arguments...)
		plist := fmt.Sprintf(`<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>Label</key><string>%s</string><key>ProgramArguments</key><array>%s</array><key>RunAtLoad</key><true/></dict></plist>`,
			opts.Identifier, plistArray(args))
		return os.WriteFile(filepath.Join(dir, opts.Identifier+".plist"), []byte(plist), 0o644)
	case "windows":
		exe, err := os.Executable()
		if err != nil {
			return err
		}
		// 评审 P0：Identifier/命令参数用 Base64 表达式注入 PS，杜绝 %q 拼接注入。
		cmdArgs := exe + " " + strings.Join(opts.Arguments, " ")
		script := `New-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name ` +
			psStringExpr(opts.Identifier) + ` -Value ` + psStringExpr(cmdArgs) + ` -PropertyType String -Force | Out-Null`
		return runPowerShell(script)
	default:
		return platform.ErrUnsupported
	}
}
func (nativeAutostart) Disable() error {
	switch runtime.GOOS {
	case "linux", "darwin":
		// Linux/macOS：删除 .desktop / plist（用默认 id）。
		id := "com.gox.app"
		if runtime.GOOS == "linux" {
			dir, err := xdgConfigDir()
			if err != nil {
				return err
			}
			return os.Remove(filepath.Join(dir, "autostart", id+".desktop"))
		}
		home, err := os.UserHomeDir()
		if err != nil {
			return err
		}
		return os.Remove(filepath.Join(home, "Library", "LaunchAgents", id+".plist"))
	case "windows":
		return runPowerShell(`Remove-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "com.gox.app" -ErrorAction SilentlyContinue`)
	default:
		return platform.ErrUnsupported
	}
}
func (nativeAutostart) IsEnabled() (bool, error) {
	switch runtime.GOOS {
	case "linux":
		dir, err := xdgConfigDir()
		if err != nil {
			return false, err
		}
		_, err = os.Stat(filepath.Join(dir, "autostart", "com.gox.app.desktop"))
		return err == nil, nil
	case "darwin":
		home, err := os.UserHomeDir()
		if err != nil {
			return false, err
		}
		_, err = os.Stat(filepath.Join(home, "Library", "LaunchAgents", "com.gox.app.plist"))
		return err == nil, nil
	case "windows":
		out, err := exec.Command("powershell", "-NoProfile", "-Command",
			`(Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run" -Name "com.gox.app" -ErrorAction SilentlyContinue) -ne $null`).Output()
		if err != nil {
			return false, err
		}
		return strings.Contains(string(out), "True"), nil
	default:
		return false, platform.ErrUnsupported
	}
}

func xdgConfigDir() (string, error) {
	if d := os.Getenv("XDG_CONFIG_HOME"); d != "" {
		return d, nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, ".config"), nil
}

func plistArray(args []string) string {
	var b strings.Builder
	for _, a := range args {
		fmt.Fprintf(&b, "<string>%s</string>", xmlEscape(a))
	}
	return b.String()
}

func xmlEscape(s string) string {
	r := strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;", `"`, "&quot;", "'", "&apos;")
	return r.Replace(s)
}

func runPowerShell(script string) error {
	out, err := exec.Command("powershell", "-NoProfile", "-Command", script).CombinedOutput()
	if err != nil {
		return fmt.Errorf("powershell: %w (%s)", err, strings.TrimSpace(string(out)))
	}
	return nil
}

// ---- 窗口状态持久化 ----

type nativeState struct{}

func (nativeState) dir() (string, error) {
	base, err := os.UserConfigDir()
	if err != nil {
		return "", err
	}
	dir := filepath.Join(base, "gox", "window-state")
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return "", err
	}
	return dir, nil
}
func (nativeState) Save(key string, state platform.WindowState) error {
	dir, err := nativeState{}.dir()
	if err != nil {
		return err
	}
	b, err := json.Marshal(state)
	if err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(dir, safeKey(key)+".json"), b, 0o644)
}
func (nativeState) Load(key string) (platform.WindowState, error) {
	dir, err := nativeState{}.dir()
	if err != nil {
		return platform.WindowState{}, err
	}
	b, err := os.ReadFile(filepath.Join(dir, safeKey(key)+".json"))
	if err != nil {
		return platform.WindowState{}, err
	}
	var st platform.WindowState
	if err := json.Unmarshal(b, &st); err != nil {
		return platform.WindowState{}, err
	}
	return st, nil
}
func (nativeState) Remove(key string) error {
	dir, err := nativeState{}.dir()
	if err != nil {
		return err
	}
	return os.Remove(filepath.Join(dir, safeKey(key)+".json"))
}

func safeKey(k string) string {
	r := strings.NewReplacer("/", "_", "\\", "_", "..", "_")
	return r.Replace(k)
}

// ---- 环境辅助 ----

func osVersion() string {
	switch runtime.GOOS {
	case "linux":
		if b, err := os.ReadFile("/etc/os-release"); err == nil {
			for _, line := range strings.Split(string(b), "\n") {
				if strings.HasPrefix(line, "PRETTY_NAME=") {
					return strings.Trim(strings.TrimPrefix(line, "PRETTY_NAME="), `"`)
				}
			}
		}
	case "darwin", "windows":
		out, err := exec.Command("sw_vers", "-productVersion").Output()
		if err == nil {
			return strings.TrimSpace(string(out))
		}
		if runtime.GOOS == "windows" {
			out, err = exec.Command("cmd", "/c", "ver").Output()
			if err == nil {
				return strings.TrimSpace(string(out))
			}
		}
	}
	return runtime.GOOS
}

func appVersion() string {
	if exe, err := os.Executable(); err == nil {
		return filepath.Base(exe)
	}
	return ""
}

func isDarkMode() bool {
	switch runtime.GOOS {
	case "darwin":
		out, err := exec.Command("defaults", "read", "-g", "AppleInterfaceStyle").Output()
		return err == nil && strings.Contains(strings.ToLower(string(out)), "dark")
	case "windows":
		out, err := exec.Command("powershell", "-NoProfile", "-Command",
			`(Get-ItemProperty -Path "HKCU:\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize" -Name AppsUseLightTheme).AppsUseLightTheme`).Output()
		return err == nil && strings.Contains(string(out), "0")
	case "linux":
		if v := os.Getenv("GTK_THEME"); v != "" {
			return strings.Contains(strings.ToLower(v), "dark")
		}
		return false
	default:
		return false
	}
}

var _ = errors.New

// platformFileOptions 把 platform.OpenOptions 转成 widgets.FileOptions
// （文件对话框底层复用 NativeFileDialog 的系统命令实现）。
func platformFileOptions(o platform.OpenOptions) widgets.FileOptions {
	filters := make([]string, 0, len(o.Filters))
	for _, f := range o.Filters {
		filters = append(filters, f.Patterns...)
	}
	return widgets.FileOptions{
		Title: o.Title, Multiple: o.Multiple, Directory: o.Directory,
		Filters: filters, DefaultPath: o.DefaultPath,
	}
}
