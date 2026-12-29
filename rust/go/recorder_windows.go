//go:build windows

package rustbackend

import (
	"os/exec"
	"syscall"
)

// hideConsole 隐藏子进程控制台窗口：ffmpeg/ffprobe 是 console 程序，
// 不加标志时录屏、分段合并、剪辑、海报/信息探测每次都会弹出 CMD 黑框
// （真机实测）。CREATE_NO_WINDOW = 0x08000000。
func hideConsole(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true, CreationFlags: 0x08000000}
}
