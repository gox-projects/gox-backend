package inspectbridge

import (
	"fmt"
	"io"
	"os"
	"strings"
	"testing"
)

// resetLogs 清空全局日志缓冲，避免测试间相互干扰。
func resetLogs() {
	logMu.Lock()
	logBuf = nil
	logSeq = 0
	logMu.Unlock()
}

// TestCapturePrintMirrorsToLogBuffer：应用直接 fmt.Println 的内容应进日志缓冲，
// 且来源标记为 stdout。这是"零改动的 print 进 Console"的核心语义。
func TestCapturePrintMirrorsToLogBuffer(t *testing.T) {
	resetLogs()
	pr, pw, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	c := &Capture{}
	c.wg.Add(1)
	go c.pump(pr, io.Discard, "stdout")

	marker := "CAPTURE_MARKER_42"
	fmt.Fprintln(pw, marker)
	_ = pw.Close()
	c.wg.Wait()
	_ = pr.Close()

	entries := logsSince(0)
	found := false
	for _, e := range entries {
		if e.Msg == marker && e.Src == "stdout" && e.Level == "log" {
			found = true
		}
	}
	if !found {
		t.Fatalf("print 内容未镜像进日志缓冲：entries=%+v", entries)
	}
}

// TestCaptureStopRestoresStdout：stop 后 os.Stdout/os.Stderr 必须恢复原文件。
func TestCaptureStopRestoresStdout(t *testing.T) {
	origOut, origErr := os.Stdout, os.Stderr
	c := startCapture()
	if c == nil {
		t.Skip("os.Pipe 不可用")
	}
	if os.Stdout == origOut {
		t.Fatal("startCapture 未接管 stdout")
	}
	c.stop()
	if os.Stdout != origOut || os.Stderr != origErr {
		t.Fatal("stop 后未恢复 stdout/stderr")
	}
	c.stop() // 幂等
	if os.Stdout != origOut {
		t.Fatal("重复 stop 破坏了 stdout")
	}
}

// TestCaptureMultiLine：一次写多行应被拆成多条日志（bufio.Scanner 按行）。
func TestCaptureMultiLine(t *testing.T) {
	resetLogs()
	pr, pw, _ := os.Pipe()
	c := &Capture{}
	c.wg.Add(1)
	go c.pump(pr, io.Discard, "stdout")

	fmt.Fprint(pw, "line-one\nline-two\nline-three\n")
	_ = pw.Close()
	c.wg.Wait()
	_ = pr.Close()

	var got []string
	for _, e := range logsSince(0) {
		if strings.HasPrefix(e.Msg, "line-") {
			got = append(got, e.Msg)
		}
	}
	if len(got) != 3 || got[0] != "line-one" || got[2] != "line-three" {
		t.Fatalf("多行未按行拆分：%v", got)
	}
}
