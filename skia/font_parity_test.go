package skia

import (
	"reflect"
	"testing"

	sk "github.com/gox-projects/gox-backend/third_party/skia/compat"
)

// TestMonoFallbackOrderMatchesRust 锁定 Skia 端等宽兜底列表的顺序。
//
// 三端字体口径一致性：Rust 后端 util.rs 的 MONO_FALLBACKS 必须与本列表
// 顺序完全一致，否则同一份 CSS 字体栈在 Skia 路径与 Rust 路径会解析出
// 不同族名——绘制端与测量端字体不一致会导致点击定位偏移。
// 修改本列表时请同步 rust/rust/src/util.rs::MONO_FALLBACKS。
func TestMonoFallbackOrderMatchesRust(t *testing.T) {
	want := []string{
		"Menlo",
		"SFMono-Regular",
		"Consolas",
		"DejaVu Sans Mono",
		"Noto Sans Mono",
		"Liberation Mono",
		"Courier New",
	}
	if !reflect.DeepEqual(monoFamilies[:len(want)], want) {
		t.Fatalf("Skia 等宽兜底顺序 = %v, want %v（须与 Rust MONO_FALLBACKS 一致）", monoFamilies[:len(want)], want)
	}
}

// TestPickFontFamilyPrefersFirstInstalledConcrete 验证字体栈语义：
// 具体族名只要本机存在就优先采用（不被 monospace 意图硬替换），
// 且返回的族名在字体管理器里真实存在——与 Rust resolve_family_stack_with 对齐。
func TestPickFontFamilyPrefersFirstInstalledConcrete(t *testing.T) {
	mgr := sk.FontMgrDefault()
	stack := "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"
	got := pickFontFamily(stack)
	if got == "" {
		t.Fatal("等宽栈不应解析为空（应为本机某个真实存在的族名）")
	}
	if !mgr.FamilyExists(got) {
		t.Fatalf("解析出的族名 %q 应在本机字体库真实存在", got)
	}
	// 解析结果必须是字体栈里出现过的具体族名之一，而不是凭空替换的固定值。
	inStack := false
	for _, cand := range []string{"SFMono-Regular", "Menlo", "Consolas"} {
		if got == cand {
			inStack = true
			break
		}
	}
	// 若栈内具体族名一个都不存在（精简 CI 环境），兜底到 monoFamilies 也合法。
	if !inStack {
		inFallback := false
		for _, f := range monoFamilies {
			if got == f {
				inFallback = true
				break
			}
		}
		if !inFallback {
			t.Errorf("解析出的族名 %q 既不在字体栈内，也不在等宽兜底列表内", got)
		}
	}
}
