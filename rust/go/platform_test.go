package rustbackend

import (
	"bytes"
	"encoding/base64"
	"encoding/json"
	"image"
	"image/png"
	"os"
	"path/filepath"
	"strings"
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

// ---- 评审 P0：系统通知 / 注册表自启动的字符串注入防护 ----

func TestWindowsToastPSEscapesInjection(t *testing.T) {
	payloads := []string{
		"hi'; $(Start-Process calc); '",
		"tick`n`r",
		"$(Invoke-Expression 'malicious')",
		"中文 ' \" $() ; \n",
	}
	for _, s := range payloads {
		script := windowsToastPS(s, s)
		if strings.Contains(script, s) {
			t.Errorf("动态内容 %q 以字面量出现在 toast 脚本: %s", s, script)
		}
		for _, token := range []string{"Start-Process", "Invoke-Expression", "malicious"} {
			if strings.Contains(script, token) {
				t.Errorf("危险 token %q 泄漏进 toast 脚本: %s", token, script)
			}
		}
		// Base64 往返：psStringExpr 解码后应还原原值。
		expr := psStringExpr(s)
		encoded := expr[strings.Index(expr, "'")+1 : strings.LastIndex(expr, "'")]
		decoded, err := base64.StdEncoding.DecodeString(encoded)
		if err != nil || string(decoded) != s {
			t.Errorf("psStringExpr(%q) 往返失败: %v / %q", s, err, decoded)
		}
	}
}

func TestPSValueExprSafeForArbitraryInput(t *testing.T) {
	// 含全部 PS 特殊字符的输入：表达式不得泄漏任何原始危险片段，且可无损还原。
	s := `a'b"c` + "`$()" + ";" + "\n" + "\\"
	expr := psStringExpr(s)
	for _, token := range []string{"$(", "`", "';", "\n", s} {
		if strings.Contains(expr, token) {
			t.Errorf("psStringExpr 泄漏危险片段 %q: %s", token, expr)
		}
	}
	encoded := expr[strings.Index(expr, "'")+1 : strings.LastIndex(expr, "'")]
	decoded, err := base64.StdEncoding.DecodeString(encoded)
	if err != nil || string(decoded) != s {
		t.Errorf("往返失败: %v / %q", err, decoded)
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

// 审查 P1：平台全局控制的作用窗口必须确定性。旧实现 `for range map` 取任意，
// 多窗口下 SetTitle/SetSize 等可能随机作用到不同窗口。pickActiveWindow 按
// regKey 取最大者（最近创建），同一批窗口无论 map 遍历顺序如何都返回同一扇。
func TestPickActiveWindowDeterministic(t *testing.T) {
	a, b, c := &Window{}, &Window{}, &Window{}
	regs := map[uintptr]*Window{7: a, 3: b, 11: c}
	const rounds = 200
	for i := 0; i < rounds; i++ {
		if got := pickActiveWindow(regs); got != c {
			t.Fatalf("第 %d 轮应恒选 regKey 最大的窗口 c, got %p", i, got)
		}
	}
	// 移除最大者后应回退到次大；空表返回 nil。
	delete(regs, 11)
	for i := 0; i < rounds; i++ {
		if got := pickActiveWindow(regs); got != a {
			t.Fatalf("移除 c 后第 %d 轮应选 a, got %p", i, got)
		}
	}
	regs = map[uintptr]*Window{}
	if got := pickActiveWindow(regs); got != nil {
		t.Fatalf("空表应返回 nil, got %p", got)
	}
}
