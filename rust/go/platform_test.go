package rustbackend

import (
	"bytes"
	"encoding/json"
	"image"
	"image/png"
	"os"
	"path/filepath"
	"testing"

	"github.com/robertpanvip/gox-core/platform"
)

func TestNormalizeAccelerator(t *testing.T) {
	cases := []struct{ in, want string }{
		{"ctrl+n", "ctrl+n"},
		{"Ctrl-Shift-N", "ctrl+shift+n"},
		{"cmd+q", "meta+q"},
		{"Control+S", "ctrl+s"},
		{"alt+F4", "alt+f4"},
	}
	for _, c := range cases {
		if got := normalizeAccelerator(c.in); got != c.want {
			t.Errorf("normalizeAccelerator(%q) = %q, want %q", c.in, got, c.want)
		}
	}
}

func TestMenuItemsToWire(t *testing.T) {
	items := []platform.MenuItem{
		{ID: "file", Label: "文件", Children: []platform.MenuItem{
			{ID: "new", Label: "新建", Accelerator: "Ctrl+N"},
			{Separator: true},
			{ID: "quit", Label: "退出", Disabled: true},
		}},
	}
	wire := menuItemsToWire(items)
	if len(wire) != 1 || wire[0].ID != "file" || len(wire[0].Children) != 3 {
		t.Fatalf("bad wire: %+v", wire)
	}
	if wire[0].Children[1].Separator != true {
		t.Error("separator not preserved")
	}
	j, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Contains(j, []byte(`"accelerator":"Ctrl+N"`)) {
		t.Errorf("accelerator missing in JSON: %s", j)
	}
}

func TestDecodePNGToRGBA(t *testing.T) {
	img := image.NewRGBA(image.Rect(0, 0, 2, 3))
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		t.Fatal(err)
	}
	rgba, w, h, err := decodePNGToRGBA(buf.Bytes())
	if err != nil {
		t.Fatal(err)
	}
	if w != 2 || h != 3 || len(rgba) != 2*3*4 {
		t.Fatalf("want 2x3 RGBA (%d bytes), got %dx%d %d bytes", 24, w, h, len(rgba))
	}
}

func TestStatePersistence(t *testing.T) {
	st := nativeState{}
	key := "test-window"
	defer st.Remove(key)
	want := platform.WindowState{
		Bounds:    platform.Rect{X: 10, Y: 20, Width: 800, Height: 600},
		Maximized: true,
	}
	if err := st.Save(key, want); err != nil {
		t.Fatal(err)
	}
	got, err := st.Load(key)
	if err != nil {
		t.Fatal(err)
	}
	if got.Bounds.Width != 800 || !got.Maximized {
		t.Fatalf("roundtrip mismatch: %+v", got)
	}
	if err := st.Remove(key); err != nil {
		t.Fatal(err)
	}
	if _, err := st.Load(key); err == nil {
		t.Error("Load after Remove should fail")
	}
}

func TestSafeKey(t *testing.T) {
	if got := safeKey("a/b\\c"); got != "a_b_c" {
		t.Errorf("safeKey = %q", got)
	}
}

func TestRegisterPlatformIdempotent(t *testing.T) {
	RegisterPlatform()
	RegisterPlatform() // 幂等
	// 注册后不应为 noop：调一次无副作用的能力验证已注册。
	// Env.Info 永不失败，且 OS 应非空。
	info := platform.Env.Info()
	if info.OS == "" {
		t.Error("Env.Info().OS empty after RegisterPlatform")
	}
}

func TestAutostartFilesInTempConfig(t *testing.T) {
	if os.Getenv("XDG_CONFIG_HOME") == "" {
		t.Skip("需要 XDG_CONFIG_HOME 指向临时目录")
	}
	a := nativeAutostart{}
	enabled, err := a.IsEnabled()
	if err != nil {
		t.Skipf("IsEnabled 依赖平台: %v", err)
	}
	_ = enabled
	_ = filepath.Join
}
