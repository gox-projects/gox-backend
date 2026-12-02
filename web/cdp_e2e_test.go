//go:build e2e

package gxweb

// cdp_e2e_test.go：浏览器 CDP 截图 + 原生输入链路 E2E。
//
// 运行（web/ 目录下）：
//   bash e2e/run.sh          # 先编译 wasm
//   go test -tags e2e -run TestCDP -v ./...
//
// 验证：
//   - 截图来自真实 Chromium Page.captureScreenshot（PNG 非空、sha256 匹配）；
//   - click 走 CDP Input 域（page.mouse.click），经浏览器原生命中 → DOM click
//     → wasm gxweb → 场景树 handler，window.__gxEvents.onClick 被写入；
//   - 能力声明 InputPath=native-translation，且不与 synthetic-tree 混淆。

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"

	"github.com/robertpanvip/gox-core/runtime/probe"
	gxscene "github.com/robertpanvip/gox-core/runtime/scene"
)

func TestCDPProbeCapabilities(t *testing.T) {
	d := NewCDPProbeDriver()
	caps := d.Capabilities()
	if !caps.Screenshot || !caps.Readback || !caps.PixelReadback {
		t.Fatalf("Web CDP 应声明截图/回读: %+v", caps)
	}
	if caps.InputPath != "native-translation" {
		t.Fatalf("CDP 输入路径应为 native-translation: %q", caps.InputPath)
	}
	// 与原 web ProbeDriver（synthetic-tree）对比：不得冒充。
	base := NewProbeDriver().Capabilities()
	if base.InputPath == "native-translation" || base.Screenshot {
		t.Fatalf("原生 memDriver 应保持 synthetic-tree/无截图: %+v", base)
	}
	v := probe.CompareInputPath(caps, base)
	if v.Status != probe.ConfUNSUPPORTED || v.CanClaimFullChain {
		t.Fatalf("CDP vs memDriver 输入链路判定错误: %+v", v)
	}
}

func TestCDPRealScreenshotAndNativeInput(t *testing.T) {
	d := NewCDPProbeDriver()
	defer d.Close()

	// Go 侧 memDriver 用一个最小实例装载（只提供结构化树观测面）；
	// 浏览器 wasm 页面自带 200x200 目标节点与 onClick handler（e2e/main.go）。
	scene := gxscene.Render(gxscene.Template{Ops: []gxscene.Op{
		{Code: gxscene.OpElem, Arg: "div"},
		{Code: gxscene.OpAttr, Key: "width", Arg: "200"},
		{Code: gxscene.OpAttr, Key: "height", Arg: "200"},
		{Code: gxscene.OpClose},
	}})
	bp := &probe.AppBlueprint{Name: "cdp-e2e", Title: "GoX CDP E2E", Kind: "gx", Build: func() any { return scene }}
	cfg := probe.OffscreenConfig{Mode: probe.RenderModeDOMMirror, Width: 800, Height: 600}
	if err := d.LoadApp(bp, cfg); err != nil {
		t.Fatalf("LoadApp: %v", err)
	}

	dir := t.TempDir()
	pngPath := filepath.Join(dir, "web-cdp.png")
	snap, err := d.Snapshot(probe.SnapshotOpts{Screenshot: true, PNGPath: pngPath, WithTree: true})
	if err != nil {
		t.Fatalf("Snapshot(Screenshot): %v", err)
	}
	if snap.PNGSha256 == "" || snap.PNGPath != pngPath {
		t.Fatalf("未产出 CDP PNG/sha256: %+v", snap)
	}
	data, err := os.ReadFile(pngPath)
	if err != nil {
		t.Fatalf("读取 CDP PNG: %v", err)
	}
	if len(data) < 1000 {
		t.Fatalf("CDP PNG 过小（疑似空白）: %d bytes", len(data))
	}
	sum := sha256.Sum256(data)
	if got := hex.EncodeToString(sum[:]); got != snap.PNGSha256 {
		t.Fatalf("sha256 不匹配: snap=%s file=%s", snap.PNGSha256, got)
	}
	t.Logf("CDP 真实 PNG: %d bytes, sha256=%s, mode=%s", len(data), snap.PNGSha256[:12], snap.Mode)

	// CDP 原生点击：目标 div 在默认 body margin 后约 (8,8)-(208,208)，点 (100,100) 命中。
	if err := d.Apply(probe.Action{Kind: "click", X: 100, Y: 100}); err != nil {
		t.Fatalf("CDP click: %v", err)
	}
	events, err := d.Events()
	if err != nil {
		t.Fatalf("读浏览器事件: %v", err)
	}
	raw, ok := events["onClick"]
	if !ok || string(raw) == "" || string(raw) == "null" {
		t.Fatalf("CDP 原生点击未触发 wasm onClick handler: %v", events)
	}
	// wasm 侧 events.Set(name, string(json)) 存的是 JSON 字符串，需先解一层。
	var payload string
	if err := json.Unmarshal(raw, &payload); err != nil {
		t.Fatalf("解析 onClick 外层字符串失败: %v (%s)", err, string(raw))
	}
	var captured struct {
		Type  string         `json:"type"`
		Data  map[string]any `json:"data"`
		Count int            `json:"count"`
	}
	if err := json.Unmarshal([]byte(payload), &captured); err != nil {
		t.Fatalf("解析 onClick 捕获失败: %v (%s)", err, payload)
	}
	if captured.Count < 1 {
		t.Fatalf("onClick 捕获次数应 >=1: %+v", captured)
	}
	t.Logf("CDP 原生点击 → onClick count=%d type=%s", captured.Count, captured.Type)
}
