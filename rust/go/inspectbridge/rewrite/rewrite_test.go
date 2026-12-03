package rewrite

import (
	"go/parser"
	"go/token"
	"strings"
	"testing"
)

func rw(t *testing.T, src string, opts Options) (string, Stats) {
	t.Helper()
	out, st, err := Rewrite("x.go", []byte(src), opts)
	if err != nil {
		t.Fatalf("Rewrite 失败: %v\n输入:\n%s", err, src)
	}
	// 输出必须是合法 Go。
	if _, err := parser.ParseFile(token.NewFileSet(), "out.go", out, 0); err != nil {
		t.Fatalf("改写结果不是合法 Go: %v\n输出:\n%s", err, out)
	}
	return string(out), st
}

func TestFmtCalls(t *testing.T) {
	src := `package main
import "fmt"
func main() {
	fmt.Println("hi")
	fmt.Printf("n=%d", 1)
	fmt.Print("x")
}
`
	out, st := rw(t, src, Options{})
	if st.FmtPrintln != 1 || st.FmtPrintf != 1 || st.FmtPrint != 1 || st.Total() != 3 {
		t.Fatalf("统计错误: %+v", st)
	}
	for _, want := range []string{
		"gxos.Println(\"hi\")",
		"gxos.Printf(\"n=%d\", 1)",
		"gxos.Print(\"x\")",
	} {
		if !strings.Contains(out, want) {
			t.Fatalf("缺少 %q\n输出:\n%s", want, out)
		}
	}
	if strings.Contains(out, "fmt.Println") || strings.Contains(out, "fmt.Printf") || strings.Contains(out, "fmt.Print(") {
		t.Fatalf("仍有未改写的 fmt 打印:\n%s", out)
	}
	if !st.ImportFmtRemoved {
		t.Fatalf("fmt import 应被移除:\n%s", out)
	}
	if !st.ImportAdded || !strings.Contains(out, DefaultImportPath) {
		t.Fatalf("inspectbridge import 应被注入:\n%s", out)
	}
}

func TestBuiltinCalls(t *testing.T) {
	src := `package main
func main() {
	print("a")
	println("b", 1)
}
`
	out, st := rw(t, src, Options{})
	if st.BuiltinPrint != 1 || st.BuiltinPrintln != 1 || st.Total() != 2 {
		t.Fatalf("统计错误: %+v", st)
	}
	if !strings.Contains(out, "gxos.Print(\"a\")") ||
		!strings.Contains(out, "gxos.Println(\"b\", 1)") {
		t.Fatalf("内置 print/println 未正确改写:\n%s", out)
	}
	if !strings.Contains(out, DefaultImportPath) {
		t.Fatalf("inspectbridge import 应被注入:\n%s", out)
	}
}

func TestShadowedBuiltinNotRewritten(t *testing.T) {
	src := `package main
func print(s string) { myPrint(s) }
func main() {
	print("用户自己的函数")
}
`
	out, st := rw(t, src, Options{})
	if st.Total() != 0 {
		t.Fatalf("被遮蔽的 print 不应改写: %+v\n%s", st, out)
	}
	if !strings.Contains(out, `print("用户自己的函数")`) {
		t.Fatalf("原调用被破坏:\n%s", out)
	}
	if strings.Contains(out, DefaultImportPath) {
		t.Fatalf("无改写时不该注入 import:\n%s", out)
	}
}

func TestShadowedFmtNotRewritten(t *testing.T) {
	src := `package main
import "fmt"
type T struct{}
func (T) Println(a ...any) {}
func main() {
	var fmt T
	fmt.Println("方法调用不是包函数")
}
`
	out, st := rw(t, src, Options{})
	if st.Total() != 0 {
		t.Fatalf("被遮蔽的 fmt 不应改写: %+v\n%s", st, out)
	}
	if strings.Contains(out, DefaultImportPath) {
		t.Fatalf("无改写时不该注入 import:\n%s", out)
	}
}

func TestFmtKeptWhenStillUsed(t *testing.T) {
	src := `package main
import "fmt"
func main() {
	fmt.Println("hi")
	fmt.Sprintf("x=%d", 1)
}
`
	out, st := rw(t, src, Options{})
	if st.ImportFmtRemoved {
		t.Fatalf("fmt 仍被 Sprintf 使用，不能移除 import:\n%s", out)
	}
	if !strings.Contains(out, `"fmt"`) {
		t.Fatalf("fmt import 丢失:\n%s", out)
	}
	if !strings.Contains(out, "fmt.Sprintf") {
		t.Fatalf("非打印调用被误改:\n%s", out)
	}
}

func TestExistingImportNotDuplicated(t *testing.T) {
	src := `package main
import (
	"fmt"
	"time"
	"github.com/gox-projects/gox-backend/rust/go/gxos"
)
func main() {
	fmt.Println("hi")
	gxos.Print("已存在")
	_ = time.Now
}
`
	out, st := rw(t, src, Options{})
	if st.ImportAdded {
		t.Fatalf("已存在 import 不该重复注入:\n%s", out)
	}
	if strings.Count(out, DefaultImportPath) != 1 {
		t.Fatalf("import 重复:\n%s", out)
	}
}

func TestSkipFlags(t *testing.T) {
	src := `package main
import "fmt"
func main() {
	fmt.Println("a")
	print("b")
}
`
	_, st := rw(t, src, Options{SkipFmt: true})
	if st.FmtPrintln != 0 || st.BuiltinPrint != 1 {
		t.Fatalf("SkipFmt 失效: %+v", st)
	}
	_, st = rw(t, src, Options{SkipBuiltin: true})
	if st.FmtPrintln != 1 || st.BuiltinPrint != 0 {
		t.Fatalf("SkipBuiltin 失效: %+v", st)
	}
}

func TestNoCallsNoChange(t *testing.T) {
	src := `package main
import "fmt"
func main() { fmt.Sprintf("x") }
`
	out, st := rw(t, src, Options{})
	if st.Total() != 0 || st.ImportAdded || st.ImportFmtRemoved {
		t.Fatalf("无调用不该有副作用: %+v", st)
	}
	if out != src {
		t.Fatalf("无调用应原样返回:\n%s", out)
	}
}

func TestObjectPrintBecomesJSONReady(t *testing.T) {
	// 核心场景：print 一个 struct，改写成 gxos.Print 后可被前端展开。
	src := `package main
type Order struct { ID int; Name string }
func main() {
	order := Order{ID: 1, Name: "x"}
	print(order)
}
`
	out, st := rw(t, src, Options{})
	if st.BuiltinPrint != 1 || !strings.Contains(out, "gxos.Print(order)") {
		t.Fatalf("对象 print 未改写:\n%s", out)
	}
}

func TestAliasFmt(t *testing.T) {
	src := `package main
import f "fmt"
func main() { f.Println("a") }
`
	out, st := rw(t, src, Options{})
	if st.FmtPrintln != 1 || !strings.Contains(out, "gxos.Println(\"a\")") {
		t.Fatalf("fmt 别名未改写: %+v\n%s", st, out)
	}
}
