package rustbackend

import (
	"runtime"
	"testing"

	app "github.com/robertpanvip/gox-core/runtime/app"
)

// Backend 实现接入接口形状（app.Backend），可注入 app.Use。
func TestBackendImplementsGxappBackend(t *testing.T) {
	var _ app.Backend = Backend{}
	b := NewBackend()
	if b.Name() != "rust" {
		t.Fatalf("Name 应为 rust, got %q", b.Name())
	}
	w, err := b.NewWindow(app.WindowConfig{Title: "x"})
	if err != nil || w == nil {
		t.Fatalf("NewWindow: err=%v win=%v", err, w)
	}
}

// 可选能力段：Describe / Capabilities / InitBackend 按 app 可选接口实现，
// Host 装配时探测注入。
func TestBackendOptionalCapabilities(t *testing.T) {
	var b app.Backend = Backend{}
	ini, ok := b.(app.BackendInitializer)
	if !ok {
		t.Fatal("应实现 BackendInitializer")
	}
	if err := ini.InitBackend(); err != nil {
		t.Fatalf("InitBackend（C ABI 预探测）: %v", err)
	}
	ini.ShutdownBackend() // 幂等空实现

	desc, ok := b.(app.BackendDescriptor)
	if !ok {
		t.Fatal("应实现 BackendDescriptor")
	}
	info := desc.Describe()
	if info.Name != "rust" || info.Version == "" || info.Protocol != "GRX3" {
		t.Fatalf("Describe 内容不完整: %+v", info)
	}

	caps, ok := b.(app.BackendCapabilities)
	if !ok {
		t.Fatal("应实现 BackendCapabilities")
	}
	c := caps.Capabilities()
	if !c.Incremental || !c.Transparent {
		t.Fatalf("Incremental/Transparent 应为 true: %+v", c)
	}
	if c.MultiWindow {
		t.Fatal("当前每窗独立 EventLoop，MultiWindow 应为 false（P4 目标态）")
	}
	// 评审 P2：精确穿透能力位 + 兼容位一致性。
	if c.MousePassthrough != (c.WindowPassthrough || c.RegionPassthrough) {
		t.Fatalf("MousePassthrough 兼容位应等于 Window||Region: %+v", c)
	}
	switch runtime.GOOS {
	case "linux":
		if !c.WindowPassthrough || !c.RegionPassthrough {
			t.Fatalf("Linux/X11 应支持整窗+区域穿透: %+v", c)
		}
	case "windows", "darwin":
		if !c.WindowPassthrough || c.RegionPassthrough {
			t.Fatalf("%s 应支持整窗、不支持区域穿透: %+v", runtime.GOOS, c)
		}
	}
}

// 评审 P1：Init/Shutdown 生命周期可重入。
// 旧实现 sync.Once 局部 err：首次失败后 Once 消耗、后续恒返回 nil；
// RegisterPlatform 也用一次性 Once，Shutdown 后无法重新注册。
// 现在带锁状态机：成功后幂等，Shutdown 后重置，重建 Host 可重新 Init+注册。
func TestBackendInitShutdownReentrant(t *testing.T) {
	b := Backend{}

	// 复位到初始态（测试隔离：其他测试可能已 Init）。
	initMu.Lock()
	initDone, initErr = false, nil
	initMu.Unlock()
	registerMu.Lock()
	platformIsRegd = false
	registerMu.Unlock()

	if err := b.InitBackend(); err != nil {
		t.Fatalf("InitBackend: %v", err)
	}
	if !initDone || !platformIsRegd {
		t.Fatalf("Init 后应标记 done 且平台已注册: done=%v regd=%v", initDone, platformIsRegd)
	}
	// 幂等：重复 Init 不重复注册（状态保持）。
	if err := b.InitBackend(); err != nil {
		t.Fatalf("InitBackend 幂等调用: %v", err)
	}
	if !platformIsRegd {
		t.Fatal("幂等 Init 不应清除注册态")
	}

	// Shutdown：清理并允许重入。
	b.ShutdownBackend()
	if initDone || initErr != nil || platformIsRegd {
		t.Fatalf("Shutdown 后应重置状态: done=%v err=%v regd=%v", initDone, initErr, platformIsRegd)
	}
	// 重建 Host：再次 Init 应重新注册成功。
	if err := b.InitBackend(); err != nil {
		t.Fatalf("Shutdown 后重新 Init: %v", err)
	}
	if !initDone || !platformIsRegd {
		t.Fatalf("重新 Init 应恢复注册态: done=%v regd=%v", initDone, platformIsRegd)
	}
}
