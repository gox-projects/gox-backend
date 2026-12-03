package gxos

import (
	"io"
	"os"
	"strings"
	"testing"
)

// captureStdout 临时接管 os.Stdout，返回写入的内容。
func captureStdout(t *testing.T, fn func()) string {
	t.Helper()
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	orig := os.Stdout
	os.Stdout = w
	fn()
	_ = w.Close()
	os.Stdout = orig
	b, _ := io.ReadAll(r)
	_ = r.Close()
	return string(b)
}

type order struct {
	ID   int    `json:"id"`
	Name string `json:"name"`
}

func TestPrintObjectGetsJSONAndNewline(t *testing.T) {
	out := captureStdout(t, func() {
		Print(order{1, "MacBook"})
	})
	want := `{"id":1,"name":"MacBook"}` + "\n"
	if out != want {
		t.Fatalf("对象应转 JSON 且换行以便展开: got %q want %q", out, want)
	}
}

func TestPrintScalarNoNewline(t *testing.T) {
	out := captureStdout(t, func() {
		Print("a", "b")
	})
	if out != "ab" {
		t.Fatalf("标量应保持 fmt.Print 语义（不换行）: got %q", out)
	}
}

func TestPrintlnObject(t *testing.T) {
	out := captureStdout(t, func() {
		Println(order{2, "x"})
	})
	want := `{"id":2,"name":"x"}` + "\n"
	if out != want {
		t.Fatalf("Println 对象: got %q want %q", out, want)
	}
}

func TestPrintfKeepsFormat(t *testing.T) {
	out := captureStdout(t, func() {
		Printf("n=%d name=%s\n", 3, "go")
	})
	if out != "n=3 name=go\n" {
		t.Fatalf("Printf 应保持格式: got %q", out)
	}
}

func TestPrintfWithObject(t *testing.T) {
	out := captureStdout(t, func() {
		Printf("order=%s\n", order{4, "z"})
	})
	if !strings.Contains(out, `{"id":4,"name":"z"}`) || !strings.HasSuffix(out, "\n") {
		t.Fatalf("Printf 的对象参数应转 JSON: got %q", out)
	}
}

func TestNilAndMixed(t *testing.T) {
	out := captureStdout(t, func() {
		Print("status", nil, 42)
	})
	// fmt.Print 在非字符串参数间自动补空格，保持与原生写法一致。
	if out != "status<nil> 42" {
		t.Fatalf("混合标量: got %q", out)
	}
}
