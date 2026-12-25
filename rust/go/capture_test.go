package rustbackend

import (
	"bytes"
	"image"
	"image/color"
	"os"
	"os/exec"
	"strconv"
	"testing"
	"time"
)

// TestCaptureScreensAndWindows 在有 DISPLAY 的环境验证屏幕/窗口枚举的真实输出。
func TestCaptureScreensAndWindows(t *testing.T) {
	if os.Getenv("DISPLAY") == "" {
		t.Skip("无 DISPLAY，跳过真实抓屏测试")
	}
	screens, err := CaptureScreens()
	if err != nil {
		t.Fatalf("CaptureScreens: %v", err)
	}
	if len(screens) == 0 {
		t.Fatal("应至少有一台显示器")
	}
	if screens[0].Bounds.Width <= 0 || screens[0].Bounds.Height <= 0 {
		t.Fatalf("显示器尺寸异常: %+v", screens[0])
	}
	windows, err := ListWindows()
	if err != nil {
		t.Fatalf("ListWindows: %v", err)
	}
	// 窗口列表应为空或合法，不报错即可（headless 可能没有可见窗口）
	for _, w := range windows {
		if w.Width <= 0 || w.Height <= 0 {
			t.Fatalf("窗口尺寸异常: %+v", w)
		}
	}
}

// TestCaptureScreenRealPixel 在 Xvfb 上把根窗口设为纯红，验证抓屏拿到的 RGBA 确实是红色。
// 这是像素级真实验证，不是纸面仿真。
func TestCaptureScreenRealPixel(t *testing.T) {
	if os.Getenv("DISPLAY") == "" {
		t.Skip("无 DISPLAY，跳过真实抓屏像素测试")
	}
	if _, err := exec.LookPath("xsetroot"); err != nil {
		t.Skip("无 xsetroot，跳过")
	}
	orig, _ := exec.Command("xsetroot", "-query").Output()
	defer func() {
		// 恢复原背景（如有）
		if s := string(orig); s != "" {
			_ = exec.Command("xsetroot", "-solid", s).Run()
		}
	}()
	if out, err := exec.Command("xsetroot", "-solid", "#ff0000").CombinedOutput(); err != nil {
		t.Fatalf("xsetroot 失败: %v %s", err, out)
	}
	waitPixel := func() (color.RGBA, error) {
		var last error
		for i := 0; i < 20; i++ {
			img, err := CaptureScreenRect(0, 0, 32, 32)
			if err != nil {
				return color.RGBA{}, err
			}
			c := img.RGBAAt(16, 16)
			if c.R > 240 && c.G < 15 && c.B < 15 {
				return c, nil
			}
			last = nil
			time.Sleep(50 * time.Millisecond)
		}
		return color.RGBA{}, last
	}
	c, err := waitPixel()
	if err != nil {
		t.Fatalf("抓屏失败: %v", err)
	}
	if c.R < 240 || c.G > 15 || c.B > 15 || c.A < 250 {
		t.Fatalf("期望纯红像素，实际 %+v", c)
	}
	small := image.NewRGBA(image.Rect(0, 0, 8, 8))
	for y := 0; y < 8; y++ {
		for x := 0; x < 8; x++ {
			small.SetRGBA(x, y, c)
		}
	}
	pngBytes, err := EncodeCapturePNG(small)
	if err != nil || !bytes.HasPrefix(pngBytes, []byte{137, 80, 78, 71, 13, 10, 26, 10}) {
		t.Fatalf("PNG 编码失败: %v", err)
	}
}

// TestCaptureWindowRealPixel 启动一个纯蓝背景的真实 X11 窗口，
// 通过 ListWindows 找到它，再按窗口 id 抓取并校验蓝色像素占比。
func TestCaptureWindowRealPixel(t *testing.T) {
	if os.Getenv("DISPLAY") == "" {
		t.Skip("无 DISPLAY，跳过真实窗口抓屏测试")
	}
	if _, err := exec.LookPath("xmessage"); err != nil {
		t.Skip("无 xmessage，跳过")
	}
	cmd := exec.Command("xmessage", "-geometry", "120x80+200+150", "-bg", "#0000ff", "-fg", "#0000ff", "capture-test")
	if err := cmd.Start(); err != nil {
		t.Fatalf("启动窗口失败: %v", err)
	}
	defer func() {
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
	}()

	var found *CaptureWindowInfo
	for i := 0; i < 30; i++ {
		ws, err := ListWindows()
		if err == nil {
			for idx := range ws {
				if ws[idx].Width >= 100 && ws[idx].Width <= 200 && ws[idx].Height >= 60 && ws[idx].Height <= 150 {
					w := ws[idx]
					found = &w
					break
				}
			}
		}
		if found != nil {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	if found == nil {
		t.Fatal("未在 ListWindows 中找到测试窗口")
	}
	id, err := strconv.ParseUint(found.ID, 10, 64)
	if err != nil {
		t.Fatalf("窗口 id 解析失败: %q %v", found.ID, err)
	}
	var img *image.RGBA
	for i := 0; i < 10; i++ {
		img, err = CaptureWindow(id)
		if err == nil && img.Bounds().Dx() > 0 {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	if err != nil {
		t.Fatalf("CaptureWindow 失败: %v", err)
	}
	blue, total := 0, 0
	for y := 0; y < img.Bounds().Dy(); y += 4 {
		for x := 0; x < img.Bounds().Dx(); x += 4 {
			c := img.RGBAAt(x, y)
			total++
			// 纯蓝背景或窗口边框：允许一定容差
			if c.B > 180 && c.R < 80 && c.G < 80 {
				blue++
			}
		}
	}
	if total == 0 || float64(blue)/float64(total) < 0.5 {
		t.Fatalf("窗口抓屏蓝色像素占比过低: %d/%d", blue, total)
	}
}
