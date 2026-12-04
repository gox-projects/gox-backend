package skia

import (
	"encoding/base64"
	"reflect"
	"strings"
	"testing"

	"github.com/robertpanvip/gox-core/widgets"
)

func TestNativeFileDialogImplementsContract(t *testing.T) {
	var d widgets.FileDialog = NewNativeFileDialog()
	if d == nil {
		t.Fatal("NewNativeFileDialog 返回 nil")
	}
}

func TestSplitPaths(t *testing.T) {
	for _, tc := range []struct {
		in   string
		want []string
	}{
		{"/tmp/a.png\n/tmp/b.png\n", []string{"/tmp/a.png", "/tmp/b.png"}},
		{"/tmp/a.jpg, /tmp/b.jpg", []string{"/tmp/a.jpg", "/tmp/b.jpg"}},
		{"  \n", nil},
		{"", nil},
	} {
		got := splitPaths(tc.in)
		if len(got) == 0 && len(tc.want) == 0 {
			continue
		}
		if !reflect.DeepEqual(got, tc.want) {
			t.Errorf("splitPaths(%q) = %v, want %v", tc.in, got, tc.want)
		}
	}
}

// ---- 评审 P0：PowerShell 命令注入防护（与 rust 后端同构）----

func TestPowershellOpenDialogScriptEscapesInjection(t *testing.T) {
	payloads := []string{
		"Images|*.png;$(Start-Process calc)",
		"bad'filter",
		"tick`n`r注入",
		"a'; Invoke-Expression 'malicious'; 'b",
		"multi\nline|*.*",
	}
	for _, filter := range payloads {
		script := powershellOpenDialogScript(filter, true)
		if strings.Contains(script, filter) {
			t.Errorf("filter %q: 原始内容泄漏进 PS 脚本: %s", filter, script)
		}
		for _, dangerous := range []string{"Start-Process", "Invoke-Expression", "`", "malicious"} {
			if strings.Contains(script, dangerous) {
				t.Errorf("filter %q: 危险 token %q 泄漏进 PS 脚本: %s", filter, dangerous, script)
			}
		}
		if !strings.Contains(script, "[Convert]::FromBase64String(") {
			t.Errorf("filter %q: 脚本未使用 Base64 解码", filter)
		}
		encoded := base64.StdEncoding.EncodeToString([]byte(filter))
		if !strings.Contains(script, encoded) {
			t.Errorf("filter %q: 脚本未包含编码后的内容", filter)
		}
		decoded, err := base64.StdEncoding.DecodeString(encoded)
		if err != nil || string(decoded) != filter {
			t.Errorf("filter %q: Base64 往返失败: %v / %q", filter, err, decoded)
		}
		if !strings.Contains(script, "$d.Multiselect = $true") {
			t.Errorf("multiple=true 未正确映射: %s", script)
		}
	}
}

func TestPowershellOpenDialogScriptMultipleFalse(t *testing.T) {
	script := powershellOpenDialogScript("All Files|*.*", false)
	if !strings.Contains(script, "$d.Multiselect = $false") {
		t.Errorf("multiple=false 未正确映射: %s", script)
	}
}
