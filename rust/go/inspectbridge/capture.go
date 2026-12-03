package inspectbridge

import (
	"bufio"
	"fmt"
	"io"
	"os"
	"sync"
)

// Capture 在调试期间接管进程的 stdout/stderr：每一行既回显到原始终端，
// 也写入 inspector Console 日志缓冲（src=stdout/stderr, level=log）。
// 这样应用代码里照常 fmt.Println(...) 就能在 Console 看到，无需改用 Log()。
//
// 实现约束：
//   - pump 里回显必须写 orig（接管的原始文件），不能写 os.Stdout/os.Stderr，
//     否则会再次进入管道形成无限递归。
//   - Log() 本身不打印任何东西，故在 pump 里调用是安全的。
//   - Go 内置 print/println 直接写 fd 2（runtime 行为），不经过 os.Stderr，
//     不在捕获范围；请用 fmt.Print* 或 log 包。
type Capture struct {
	origOut, origErr *os.File
	prOut, pwOut     *os.File
	prErr, pwErr     *os.File
	wg               sync.WaitGroup
	once             sync.Once
}

// startCapture 开始接管。若系统不支持 os.Pipe 则返回 nil，不影响应用正常运行。
func startCapture() *Capture {
	c := &Capture{origOut: os.Stdout, origErr: os.Stderr}
	var err error
	if c.prOut, c.pwOut, err = os.Pipe(); err != nil {
		return nil
	}
	if c.prErr, c.pwErr, err = os.Pipe(); err != nil {
		_ = c.prOut.Close()
		_ = c.pwOut.Close()
		return nil
	}
	os.Stdout = c.pwOut
	os.Stderr = c.pwErr
	c.wg.Add(2)
	go c.pump(c.prOut, c.origOut, "stdout")
	go c.pump(c.prErr, c.origErr, "stderr")
	return c
}

func (c *Capture) pump(r *os.File, orig io.Writer, src string) {
	defer c.wg.Done()
	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 64*1024), 1024*1024) // 容忍较长的单行日志
	for sc.Scan() {
		line := sc.Text()
		_, _ = fmt.Fprintln(orig, line) // 保持终端可见（写原始文件，避免递归）
		LogSrc("log", line, src)        // 镜像进 Console
	}
}

// stop 恢复标准输出并等待管道排空。幂等，可安全重复调用。
func (c *Capture) stop() {
	if c == nil {
		return
	}
	c.once.Do(func() {
		os.Stdout = c.origOut
		os.Stderr = c.origErr
		_ = c.pwOut.Close()
		_ = c.pwErr.Close()
		c.wg.Wait()
		_ = c.prOut.Close()
		_ = c.prErr.Close()
	})
}
