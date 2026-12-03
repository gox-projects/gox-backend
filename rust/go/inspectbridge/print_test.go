package inspectbridge

import (
	"encoding/json"
	"io"
	"os"
	"strings"
	"testing"
)

type sampleOrder struct {
	ID     int      `json:"id"`
	Name   string   `json:"name"`
	Tags   []string `json:"tags"`
	Active bool     `json:"active"`
}

func TestMaybeJSON(t *testing.T) {
	// 结构化对象 → JSON 字符串
	for _, x := range []any{
		map[string]any{"a": 1, "b": "x"},
		[]int{1, 2, 3},
		sampleOrder{1, "o", []string{"a"}, true},
		&sampleOrder{2, "p", []string{"b"}, false},
	} {
		got := maybeJSON(x)
		s, ok := got.(string)
		if !ok {
			t.Fatalf("结构化对象应转 JSON 字符串, got %T (%v)", got, got)
		}
		if !json.Valid([]byte(s)) {
			t.Fatalf("非法 JSON: %s", s)
		}
	}

	// 标量保持原样
	if got := maybeJSON("hello"); got != "hello" {
		t.Fatalf("字符串应原样, got %v", got)
	}
	if got := maybeJSON(42); got != 42 {
		t.Fatalf("数字应原样, got %v", got)
	}
	if got := maybeJSON(nil); got != nil {
		t.Fatalf("nil 应原样, got %v", got)
	}
}

// TestPrintStructuredObject：Print 一个 struct/map，stdout 得到的是可展开 JSON。
func TestPrintStructuredObject(t *testing.T) {
	orig := os.Stdout
	pr, pw, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	os.Stdout = pw
	Print(sampleOrder{7, "订单七", []string{"go", "rust"}, true})
	_ = pw.Close()
	os.Stdout = orig
	b, _ := io.ReadAll(pr)
	_ = pr.Close()

	line := strings.TrimSpace(string(b))
	if !json.Valid([]byte(line)) {
		t.Fatalf("Print 对象输出应是 JSON: %q", line)
	}
	var v sampleOrder
	if err := json.Unmarshal([]byte(line), &v); err != nil || v.ID != 7 || v.Name != "订单七" {
		t.Fatalf("JSON 内容错误: %q err=%v", line, err)
	}
}

// TestPrintScalarsText：Print 标量应像 fmt.Println 输出纯文本。
func TestPrintScalarsText(t *testing.T) {
	orig := os.Stdout
	pr, pw, _ := os.Pipe()
	os.Stdout = pw
	Print("用户点击", 42)
	_ = pw.Close()
	os.Stdout = orig
	b, _ := io.ReadAll(pr)
	_ = pr.Close()

	if strings.TrimSpace(string(b)) != "用户点击 42" {
		t.Fatalf("标量输出错误: %q", string(b))
	}
}
