// Package rewrite 提供编译期源码改写：把普通的打印调用换成 inspectbridge 的可展开打印。
//
// 设计目标：业务代码照常写 fmt.Println / print / println，无需 import inspectbridge、
// 无需改成专用 API。构建前跑一次本工具，对象打印就会在 inspector Console 里直接展开。
//
// 运行时无法拦截 Go 内置 print/println（它们直写 fd 2），但编译期改写可以：
// 直接把源码里的调用节点换成 inspectbridge.Print，等价于零改动的打印体验。
package rewrite

import (
	"bytes"
	"go/ast"
	"go/format"
	"go/parser"
	"go/token"
	"strconv"
	"strings"
)

// DefaultImportPath 是 gxos（统一打印入口）的默认 import 路径。
const DefaultImportPath = "github.com/gox-projects/gox-backend/rust/go/gxos"

// Options 控制改写行为。零值表示全部开启（推荐）。
type Options struct {
	// ImportPath 注入的 inspectbridge 路径；空则用 DefaultImportPath。
	ImportPath string
	// SkipFmt 为 true 时不改写 fmt.Println/Printf/Print。
	SkipFmt bool
	// SkipBuiltin 为 true 时不改写内置 print/println。
	SkipBuiltin bool
}

func (o Options) importPath() string {
	if o.ImportPath != "" {
		return o.ImportPath
	}
	return DefaultImportPath
}

// Stats 记录本次改写各类调用的数量。
type Stats struct {
	FmtPrintln      int
	FmtPrintf       int
	FmtPrint        int
	BuiltinPrint    int
	BuiltinPrintln  int
	ImportAdded     bool
	ImportFmtRemoved bool
}

func (s Stats) Total() int {
	return s.FmtPrintln + s.FmtPrintf + s.FmtPrint + s.BuiltinPrint + s.BuiltinPrintln
}

// Rewrite 改写一段 Go 源码。fname 仅用于错误信息，可为空。
// 若没有任何可改写调用，返回原样 src 与零 Stats。
func Rewrite(fname string, src []byte, opts Options) ([]byte, Stats, error) {
	var st Stats
	fset := token.NewFileSet()
	f, err := parser.ParseFile(fset, fname, src, parser.ParseComments)
	if err != nil {
		return nil, st, err
	}

	fmtImported, fmtAlias := fmtImportInfo(f)
	shadow := collectShadowed(f)

	changed := 0
	ast.Inspect(f, func(n ast.Node) bool {
		call, ok := n.(*ast.CallExpr)
		if !ok || len(call.Args) == 0 {
			return true
		}
		switch sel := call.Fun.(type) {
		case *ast.SelectorExpr:
			if opts.SkipFmt || !fmtImported || shadow[fmtAlias] {
				return true
			}
			id, ok := sel.X.(*ast.Ident)
			if !ok || id.Name != fmtAlias {
				return true
			}
			switch sel.Sel.Name {
			case "Println":
				call.Fun = gxosIdent("Println", sel.Pos())
				st.FmtPrintln++
				changed++
			case "Printf":
				call.Fun = gxosIdent("Printf", sel.Pos())
				st.FmtPrintf++
				changed++
			case "Print":
				call.Fun = gxosIdent("Print", sel.Pos())
				st.FmtPrint++
				changed++
			}
		case *ast.Ident:
			if opts.SkipBuiltin || !isBuiltinName(sel.Name, shadow) {
				return true
			}
			switch sel.Name {
			case "print":
				call.Fun = gxosIdent("Print", sel.Pos())
				st.BuiltinPrint++
				changed++
			case "println":
				call.Fun = gxosIdent("Println", sel.Pos())
				st.BuiltinPrintln++
				changed++
			}
		}
		return true
	})

	if changed == 0 {
		return src, st, nil
	}

	// 决定是否仍需要 fmt import。
	if fmtImported && !fmtStillUsed(f, fmtAlias) {
		if removeImport(f, "fmt") {
			st.ImportFmtRemoved = true
		}
	}
	if addImport(f, opts.importPath()) {
		st.ImportAdded = true
	}

	var buf bytes.Buffer
	if err := format.Node(&buf, fset, f); err != nil {
		return nil, st, err
	}
	// format.Node 不保证末尾换行，统一补一个。
	out := buf.Bytes()
	if len(out) > 0 && out[len(out)-1] != '\n' {
		out = append(out, '\n')
	}
	return out, st, nil
}

func gxosIdent(name string, pos token.Pos) *ast.SelectorExpr {
	x := ast.NewIdent("gxos")
	x.NamePos = pos
	sel := ast.NewIdent(name)
	sel.NamePos = pos
	return &ast.SelectorExpr{X: x, Sel: sel}
}

// fmtImportInfo 返回文件是否 import 了 fmt，以及它的本地别名（默认 fmt）。
func fmtImportInfo(f *ast.File) (bool, string) {
	for _, imp := range f.Imports {
		p, _ := strconv.Unquote(imp.Path.Value)
		if p != "fmt" {
			continue
		}
		if imp.Name != nil {
			if imp.Name.Name == "_" || imp.Name.Name == "." {
				return false, "fmt"
			}
			return true, imp.Name.Name
		}
		return true, "fmt"
	}
	return false, "fmt"
}

// isBuiltinName 判断标识符是否是未被遮蔽的内置 print/println。
func isBuiltinName(name string, shadow map[string]bool) bool {
	if name != "print" && name != "println" {
		return false
	}
	return !shadow[name]
}

// collectShadowed 收集所有可能遮蔽内置标识符的用户声明名字。
// 采用保守策略：只要文件里任意位置声明了 print/println/fmt，就认为被遮蔽，
// 宁可漏改也不误改（误改会把用户自己的函数换成 inspectbridge.Print）。
func collectShadowed(f *ast.File) map[string]bool {
	out := map[string]bool{}
	add := func(id *ast.Ident) {
		if id != nil {
			out[id.Name] = true
		}
	}
	ast.Inspect(f, func(n ast.Node) bool {
		switch d := n.(type) {
		case *ast.FuncDecl:
			add(d.Name)
		case *ast.TypeSpec:
			add(d.Name)
		case *ast.ValueSpec:
			for _, id := range d.Names {
				add(id)
			}
		case *ast.AssignStmt:
			if d.Tok == token.DEFINE {
				for _, e := range d.Lhs {
					if id, ok := e.(*ast.Ident); ok {
						add(id)
					}
				}
			}
		case *ast.RangeStmt:
			if d.Tok == token.DEFINE {
				if id, ok := d.Key.(*ast.Ident); ok {
					add(id)
				}
				if id, ok := d.Value.(*ast.Ident); ok {
					add(id)
				}
			}
		case *ast.Field:
			for _, id := range d.Names {
				add(id)
			}
		}
		return true
	})
	return out
}

// fmtStillUsed 检查改写后 fmt 标识符是否还出现在语句中（排除 import 声明本身）。
func fmtStillUsed(f *ast.File, alias string) bool {
	used := false
	ast.Inspect(f, func(n ast.Node) bool {
		if gd, ok := n.(*ast.GenDecl); ok && gd.Tok == token.IMPORT {
			return false // 跳过整个 import 声明
		}
		if id, ok := n.(*ast.Ident); ok && id.Name == alias {
			used = true
			return false
		}
		return true
	})
	return used
}

// addImport 在文件里加入 import path，若已存在则不重复。返回是否新增。
func addImport(f *ast.File, path string) bool {
	for _, imp := range f.Imports {
		p, _ := strconv.Unquote(imp.Path.Value)
		if p == path {
			return false
		}
	}
	spec := &ast.ImportSpec{Path: &ast.BasicLit{Kind: token.STRING, Value: strconv.Quote(path)}}
	var decl *ast.GenDecl
	for _, d := range f.Decls {
		if gd, ok := d.(*ast.GenDecl); ok && gd.Tok == token.IMPORT {
			decl = gd
			break
		}
	}
	if decl == nil {
		decl = &ast.GenDecl{Tok: token.IMPORT}
		f.Decls = append([]ast.Decl{decl}, f.Decls...)
	}
	decl.Specs = append(decl.Specs, spec)
	// 单个 import（无括号）加第二项会破坏语法，统一强制括号。
	decl.Lparen = decl.TokPos
	decl.Rparen = decl.TokPos
	f.Imports = append(f.Imports, spec)
	return true
}

// removeImport 删除指定路径的 import，返回是否删除。
func removeImport(f *ast.File, path string) bool {
	var decl *ast.GenDecl
	for _, d := range f.Decls {
		if gd, ok := d.(*ast.GenDecl); ok && gd.Tok == token.IMPORT {
			decl = gd
			break
		}
	}
	if decl == nil {
		return false
	}
	kept := decl.Specs[:0]
	removed := false
	newImports := f.Imports[:0]
	for _, s := range decl.Specs {
		imp, ok := s.(*ast.ImportSpec)
		if !ok {
			kept = append(kept, s)
			continue
		}
		p, _ := strconv.Unquote(imp.Path.Value)
		if p == path {
			removed = true
			continue
		}
		kept = append(kept, s)
	}
	decl.Specs = kept
	if len(decl.Specs) == 0 {
		// 整个 import 声明删掉。
		out := f.Decls[:0]
		for _, d := range f.Decls {
			if d == decl {
				continue
			}
			out = append(out, d)
		}
		f.Decls = out
	}
	for _, imp := range f.Imports {
		p, _ := strconv.Unquote(imp.Path.Value)
		if p != path {
			newImports = append(newImports, imp)
		}
	}
	f.Imports = newImports
	return removed
}

// IsGoFile 判断路径是否 Go 源文件（排除 _test.go 由调用方决定）。
func IsGoFile(name string) bool {
	return strings.HasSuffix(name, ".go")
}
