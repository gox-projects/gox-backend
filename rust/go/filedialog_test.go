package rustbackend

import (
	"encoding/base64"
	"reflect"
	"strings"
	"testing"

	"github.com/robertpanvip/gox-core/widgets"
)

func TestRustNativeFileDialogImplementsContract(t *testing.T) {
	var d widgets.FileDialog = NewNativeFileDialog()
	if d == nil {
		t.Fatal("NewNativeFileDialog 返回 nil")
	}
}

func TestSplitDialogPaths(t *testing.T) {
	got := splitDialogPaths("/tmp/a.png\n/tmp/b.png\n")
	want := []string{"/tmp/a.png", "/tmp/b.png"}
	if !reflect.DeepEqual(got, want) {
		t.Errorf("splitDialogPaths = %v, want %v", got, want)
	}
}

// ---- 评审 P0：PowerShell 命令注入防护 ----

func TestPowershellOpenDialogScriptEscapesInjection(t *testing.T) {
	// 单引号、反引号、$()、分号、换行——任何进入脚本源码都可能导致命令注入。
	payloads := []string{
		"Images|*.png;$(Start-Process calc)",
		"bad'filter",
		"tick`n`r注入",
		"a'; Invoke-Expression 'malicious'; 'b",
		"multi\nline|*.*",
	}
	for _, filter := range payloads {
		script := powershellOpenDialogScript(filter, true)
		// 动态内容整体不得以字面量进入脚本源码（Base64 后只剩字母数字+/=）。
		if strings.Contains(script, filter) {
			t.Errorf("filter %q: 原始内容泄漏进 PS 脚本: %s", filter, script)
		}
		// payload 特有的恶意 token 不得出现（脚本固有分隔符 ;/$ 不在此列）。
		for _, dangerous := range []string{"Start-Process", "Invoke-Expression", "`", "malicious"} {
			if strings.Contains(script, dangerous) {
				t.Errorf("filter %q: 危险 token %q 泄漏进 PS 脚本: %s", filter, dangerous, script)
			}
		}
		// 脚本必须走 Base64 解码，且解码后完整还原动态内容。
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
