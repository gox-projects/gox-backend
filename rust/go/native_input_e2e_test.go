//go:build e2e_gpu

package rustbackend

// native_input_e2e_test.go：真实 GPU 下验证完整原生输入链路（坐标→Rust命中→
// InputEvent→postEvent→dispatcher→场景树→signal 更新）。
// 运行：go test -tags e2e_gpu -run TestNativeInputE2E ./...

import (
	"strings"
	"testing"

	"github.com/robertpanvip/gox-core/runtime/probe"
)

func TestNativeInputE2E(t *testing.T) {
	p := NewNativeInputDriver()
	bp := nativeCounterBlueprint()
	if err := p.LoadApp(bp, probe.OffscreenConfig{Mode: probe.RenderModeGPUOffscreen, Width: bp.Width, Height: bp.Height, App: bp.Name}); err != nil {
		t.Fatal("LoadApp:", err)
	}
	defer p.Close()

	// 初始快照：count=0，按钮带 data-action=inc。
	snap0, err := p.Snapshot(probe.SnapshotOpts{WithTree: true})
	if err != nil {
		t.Fatal("初始快照:", err)
	}
	if !treeHasTextNative(snap0, "count=0") {
		t.Fatal("初始应 count=0")
	}
	if len(probe.CandidatesFromTree(snap0)) == 0 {
		t.Fatal("初始树应含可交互候选")
	}

	// 经原生链路点击 data-action=inc（选择器→坐标→Rust命中→回投→派发）。
	if err := p.Apply(probe.Action{Kind: "click", NodeID: "data-action=inc"}); err != nil {
		t.Fatal("原生 click 失败:", err)
	}
	_ = p.WaitIdle()

	// 验证：事件确实经过原生回投链路（dispatched>0），且经 Rust 真实命中（hits>0）。
	if p.dispatched == 0 {
		t.Fatal("事件未经过 Window.dispatcher 回投链路")
	}
	if p.hits == 0 {
		t.Fatal("点击未经 Rust 真实命中测试")
	}
	// 验证：signal 更新可观测（count=1）。
	snap1, err := p.Snapshot(probe.SnapshotOpts{WithTree: true})
	if err != nil {
		t.Fatal("点击后快照:", err)
	}
	if !treeHasTextNative(snap1, "count=1") {
		t.Fatal("原生点击应触发 signal 更新 count=1")
	}
	t.Logf("原生输入链路生效：Rust 命中 %d 次，dispatcher 派发 %d 次，count 0→1", p.hits, p.dispatched)
}

func treeHasTextNative(snap *probe.Snapshot, want string) bool {
	for _, n := range probe.FlattenTree(snap.Tree) {
		if strings.Contains(n.Text, want) {
			return true
		}
	}
	return false
}
