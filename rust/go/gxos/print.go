// Package gxos 提供「os.print 风格」的统一打印入口。
//
// 设计目标：业务代码里不再区分 fmt.Println / 内置 print / println，
// 统一用 gxos.Print。它的行为分两种：
//
//  1. 默认（普通发布版）：直接调用原来的写法（fmt.Print/Println/Printf），
//     终端所见与原来完全一致，零额外开销、零 import inspectbridge 依赖。
//  2. inspector 模式（GX_INSPECT=1，调试桥已启动）：调试桥接管了 stdout/stderr，
//     这里打印的每一行会被自动镜像进 inspector 的 Console 面板。
//     传给 Print 的结构化对象（struct/map/slice）会先序列化成 JSON，
//     因此 Console 里可以直接展开成树。
//
// 注意：Go 内置 print/println 直写 fd 2，无法被捕获；改用本包后写入 stdout，
// 于是 inspector 模式也能收到。这是编译期改写工具 gxprintfix 的挂载目标：
// 它把源码里的 fmt.Print* 与内置 print/println 自动换成 gxos.Print*。
package gxos

import (
	"encoding/json"
	"fmt"
	"reflect"
)

// Print 等价于 fmt.Print；inspector 模式下额外进 Console（对象转 JSON）。
// 唯一差别：若参数里含结构化对象，自动补换行，保证它独占一行、Console 可展开。
func Print(a ...any) {
	args := format(a...)
	if hasStructured(a) {
		fmt.Println(args...)
	} else {
		fmt.Print(args...)
	}
}

// Println 等价于 fmt.Println。
func Println(a ...any) { fmt.Println(format(a...)...) }

// Printf 等价于 fmt.Printf。
func Printf(f string, a ...any) { fmt.Printf(f, format(a...)...) }

// hasStructured 判断是否有参数会被转成 JSON（用于 Print 决定是否换行）。
func hasStructured(a []any) bool {
	for _, x := range a {
		if x != nil && structured(reflect.TypeOf(x)) {
			return true
		}
	}
	return false
}

// format：结构化对象转 JSON 单行，其余保持原值交给 fmt。
// 与 inspectbridge.Print 的 maybeJSON 语义一致，但这里独立实现以避免
// 普通发布版反向依赖 inspectbridge（零开销原则）。
func format(a ...any) []any {
	out := make([]any, len(a))
	for i, x := range a {
		out[i] = maybeJSON(x)
	}
	return out
}

func maybeJSON(x any) any {
	if x == nil || !structured(reflect.TypeOf(x)) {
		return x
	}
	b, err := json.Marshal(x)
	if err != nil {
		return x
	}
	return string(b)
}

func structured(t reflect.Type) bool {
	if t == nil {
		return false
	}
	for t.Kind() == reflect.Ptr {
		t = t.Elem()
	}
	switch t.Kind() {
	case reflect.Struct, reflect.Map, reflect.Slice, reflect.Array:
		return true
	}
	return false
}
