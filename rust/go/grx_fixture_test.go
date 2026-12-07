package rustbackend

import (
	"bytes"
	"encoding/binary"
	"os"
	"path/filepath"
	"testing"

	sce "github.com/robertpanvip/gox-core/runtime/scene"
)

// 跨语言 GRX 协议 Golden Fixtures（PROTOCOL.md §六）。
//
// 本测试用真实序列化器生成四种帧的字节，写入共享目录 ../../testdata/grx/，
// 供 Go 与 Rust 两侧读取同一批二进制数据做字节级回归。
// 默认行为：若 fixture 已存在则比对字节完全一致（防止序列化漂移）；
// 首次或设置 GRX_FIXTURE_GEN=1 时重新生成。
//
// 变更协议字段的正确流程：先 Go 重新生成 fixture，再让 Rust 测试读同一份
// 并通过——两侧都通过才算协议一致。

const grxFixtureDir = "../../testdata/grx"

// fixtureTree 构造一棵稳定的场景树：root + 2 子节点，含属性/文本/事件。
// 节点 ID 用十进制字符串且与整数形态一致，便于 GRX1（字符串 id）与
// GRX3（u64 node_id）两侧断言同一逻辑节点。
func fixtureTree() *sce.Node {
	text := func(id sce.NodeID, s string) *sce.Node {
		return &sce.Node{
			Type: sce.NodeText, ID: id, Kind: "#text", Text: s,
			Props: map[string]any{},
		}
	}
	return &sce.Node{
		Type: sce.NodeDiv, ID: 1, Kind: "div",
		Props: map[string]any{"bg": "#fff", "width": "100"},
		Handlers: map[string]any{},
		Children: []*sce.Node{
			{Type: sce.NodeDiv, ID: 2, Kind: "span", Props: map[string]any{"color": "red"}, Handlers: map[string]any{}},
			text(3, "hello"),
		},
	}
}

// fixtureChanges 构造一组覆盖多种动作的增量变更（属性/文本/移除）。
func fixtureChanges() []sce.Change {
	return []sce.Change{
		{Kind: sce.ChangeSetAttr, NodeID: "2", Key: "color", Value: "blue"},
		{Kind: sce.ChangeSetText, NodeID: "3", Value: "world"},
		{Kind: sce.ChangeRemoveChild, NodeID: "1", ChildID: "2"},
	}
}

type grxFixture struct {
	name string
	data []byte
}

func buildGRXFixtures(t *testing.T) []grxFixture {
	root := fixtureTree()
	changes := fixtureChanges()

	g1, err := serializeFrameBin(root, 800, 600)
	if err != nil {
		t.Fatalf("GRX1 序列化失败: %v", err)
	}
	g3, err := serializeFrameBinV3(root, 800, 600)
	if err != nil {
		t.Fatalf("GRX3 序列化失败: %v", err)
	}
	d2, ok := serializeDelta(changes, root, 800, 600)
	if !ok {
		t.Fatal("GRX2 增量序列化失败")
	}
	d3, ok := serializeDeltaV3(changes, root, 800, 600)
	if !ok {
		t.Fatal("GRX3D 增量序列化失败")
	}
	return []grxFixture{
		{"grx1_full.bin", g1},
		{"grx3_full.bin", g3},
		{"grx2_delta.bin", d2},
		{"grx3_delta.bin", d3},
	}
}

// grxFixtureMagic 返回帧首 4 字节的小端 u32。
func grxFixtureMagic(b []byte) uint32 {
	if len(b) < 4 {
		return 0
	}
	return binary.LittleEndian.Uint32(b[:4])
}

func TestGRXGoldenFixtures(t *testing.T) {
	fixtures := buildGRXFixtures(t)

	wantMagics := map[string]uint32{
		"grx1_full.bin": 0x31585247,
		"grx3_full.bin": 0x33585247,
		"grx2_delta.bin": 0x32585247,
		"grx3_delta.bin": 0x33585248,
	}

	// 自检：四个 magic 必须两两不同，尤其 GRX3 Full ≠ GRX3D Delta。
	seen := map[uint32]string{}
	for _, f := range fixtures {
		m := grxFixtureMagic(f.data)
		if m != wantMagics[f.name] {
			t.Errorf("%s magic = 0x%08X, want 0x%08X", f.name, m, wantMagics[f.name])
		}
		if prev, dup := seen[m]; dup {
			t.Errorf("magic 0x%08X 被 %s 与 %s 共用，必须唯一", m, prev, f.name)
		}
		seen[m] = f.name
	}

	gen := os.Getenv("GRX_FIXTURE_GEN") == "1"
	if err := os.MkdirAll(grxFixtureDir, 0o755); err != nil {
		t.Fatal(err)
	}
	for _, f := range fixtures {
		path := filepath.Join(grxFixtureDir, f.name)
		if gen {
			if err := os.WriteFile(path, f.data, 0o644); err != nil {
				t.Fatalf("生成 %s 失败: %v", path, err)
			}
			t.Logf("已生成 fixture: %s (%d bytes)", path, len(f.data))
			continue
		}
		existing, err := os.ReadFile(path)
		if os.IsNotExist(err) {
			t.Fatalf("fixture %s 不存在，请设置 GRX_FIXTURE_GEN=1 首次生成", path)
		}
		if err != nil {
			t.Fatal(err)
		}
		if !bytes.Equal(existing, f.data) {
			t.Errorf("%s 与序列化器输出不一致：fixture 已过时，请重新生成（GRX_FIXTURE_GEN=1）", path)
		}
	}
}
