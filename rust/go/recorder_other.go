//go:build !windows

package rustbackend

import "os/exec"

// hideConsole 非 Windows 平台无控制台窗口问题，空实现。
func hideConsole(cmd *exec.Cmd) {}
