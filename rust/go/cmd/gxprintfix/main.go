// gxprintfix — 编译期把普通打印调用改写成 gxos.Print*（os.print 风格统一入口）。
//
// 改写规则：
//
//	fmt.Println(x) → gxos.Println(x)
//	fmt.Printf(f,..) → gxos.Printf(f,..)
//	fmt.Print(x)   → gxos.Print(x)
//	print(x)       → gxos.Print(x)      // 内置 print，写 fd2 原本捕获不到
//	println(x)     → gxos.Println(x)
//
// 被用户同名声明遮蔽的 print/println/fmt 不会误改；不再使用的 fmt import 自动移除，
// 并注入 gxos import（已存在则不重复）。
//
// 用法：
//
//	gxprintfix -w <path>...              # 写回（path 可为文件或目录，目录递归）
//	gxprintfix <path>...                 # 默认 dry-run，只打印将改动的文件与统计
//	gxprintfix -w -exclude _test.go <dir>
//	gxprintfix -w -skip-builtin <dir>    # 只改 fmt 调用，保留内置 print
//	gxprintfix -w -skip-fmt <dir>        # 只改内置 print，保留 fmt 调用
//
// 典型集成：go generate / Makefile 在 go build 之前对应用源码跑一次。
package main

import (
	"flag"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strings"

	"github.com/gox-projects/gox-backend/rust/go/inspectbridge/rewrite"
)

func main() {
	write := flag.Bool("w", false, "写回文件（默认只 dry-run 预览）")
	skipFmt := flag.Bool("skip-fmt", false, "不改写 fmt.Print* 调用")
	skipBuiltin := flag.Bool("skip-builtin", false, "不改写内置 print/println")
	importPath := flag.String("import", "", "gxos 的 import 路径（默认 "+rewrite.DefaultImportPath+"）")
	exclude := flag.String("exclude", "", "逗号分隔的路径子串，命中则跳过")
	flag.Usage = func() {
		fmt.Fprintln(os.Stderr, "用法: gxprintfix [-w] [-skip-fmt] [-skip-builtin] [-import path] [-exclude a,b] <file|dir>...")
		flag.PrintDefaults()
	}
	flag.Parse()
	paths := flag.Args()
	if len(paths) == 0 {
		flag.Usage()
		os.Exit(2)
	}

	opts := rewrite.Options{ImportPath: *importPath, SkipFmt: *skipFmt, SkipBuiltin: *skipBuiltin}
	var excludes []string
	for _, e := range strings.Split(*exclude, ",") {
		if e = strings.TrimSpace(e); e != "" {
			excludes = append(excludes, e)
		}
	}

	type result struct {
		path string
		out  []byte
		st   rewrite.Stats
	}
	var results []result
	scanned := 0

	for _, p := range paths {
		err := filepath.Walk(p, func(path string, info os.FileInfo, err error) error {
			if err != nil {
				return err
			}
			if info.IsDir() {
				base := info.Name()
				if base == ".git" || base == "vendor" || base == "target" || base == "node_modules" {
					return filepath.SkipDir
				}
				return nil
			}
			if !rewrite.IsGoFile(path) {
				return nil
			}
			for _, ex := range excludes {
				if strings.Contains(filepath.ToSlash(path), ex) {
					return nil
				}
			}
			scanned++
			src, err := os.ReadFile(path)
			if err != nil {
				return err
			}
			out, st, err := rewrite.Rewrite(path, src, opts)
			if err != nil {
				return fmt.Errorf("解析 %s 失败: %w", path, err)
			}
			if st.Total() > 0 {
				results = append(results, result{path: path, out: out, st: st})
			}
			return nil
		})
		if err != nil {
			fmt.Fprintln(os.Stderr, "错误:", err)
			os.Exit(1)
		}
	}

	sort.Slice(results, func(i, j int) bool { return results[i].path < results[j].path })

	if !*write {
		fmt.Printf("dry-run：扫描 %d 个 .go 文件，%d 个需要改写（加 -w 写回）\n", scanned, len(results))
		for _, r := range results {
			fmt.Printf("  %s  %s\n", r.path, statStr(r.st))
		}
		return
	}

	for _, r := range results {
		if err := os.WriteFile(r.path, r.out, 0644); err != nil {
			fmt.Fprintf(os.Stderr, "写入 %s 失败: %v\n", r.path, err)
			os.Exit(1)
		}
		fmt.Printf("改写 %s  %s\n", r.path, statStr(r.st))
	}
	fmt.Printf("完成：%d 个文件已改写\n", len(results))
}

func statStr(st rewrite.Stats) string {
	var b strings.Builder
	pair := func(name string, n int) {
		if n > 0 {
			fmt.Fprintf(&b, "%s=%d ", name, n)
		}
	}
	pair("fmt.Println", st.FmtPrintln)
	pair("fmt.Printf", st.FmtPrintf)
	pair("fmt.Print", st.FmtPrint)
	pair("print", st.BuiltinPrint)
	pair("println", st.BuiltinPrintln)
	return strings.TrimSpace(b.String())
}
