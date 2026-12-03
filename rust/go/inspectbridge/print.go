package inspectbridge

import (
	"encoding/json"
	"fmt"
	"reflect"
)

// Print 像 fmt.Println 一样打印，但对结构化对象（struct/map/slice/数组/指针）
// 自动序列化为 JSON 单行输出。这样在 inspector Console 里可以直接展开成树，
// 而普通字符串/数字保持原样。
//
// 用法与 fmt.Println 完全一致，可直接替换：
//
//	fmt.Println("订单已提交")                 // 普通文本
//	inspectbridge.Print(order)               // 对象 → JSON，Console 可展开
//	inspectbridge.Print("订单", order, 200)  // 多参数，对象部分单独 JSON 化
//
// 它总是写 stdout：调试桥开启时自动进 Console，未开启时就是普通打印，
// 因此业务代码无需任何条件判断。
func Print(v ...any) {
	fmt.Println(formatPrintArgs(v...)...)
}

// Printf 与 Print 相同，但支持 fmt 风格的格式串。注意：格式参数里的结构化
// 对象会先转成 JSON 字符串，因此 %s 打对象得到的是 JSON 文本。
func Printf(format string, v ...any) {
	for i := range v {
		v[i] = maybeJSON(v[i])
	}
	fmt.Printf(format+"\n", v...)
}

// formatPrintArgs 把每个参数转成字符串；复合类型转 JSON，标量用 fmt.Sprint。
func formatPrintArgs(v ...any) []any {
	out := make([]any, len(v))
	for i, x := range v {
		out[i] = maybeJSON(x)
	}
	return out
}

// maybeJSON：复合类型 → JSON 字符串；失败或标量 → 原值交 fmt 处理。
func maybeJSON(x any) any {
	if x == nil {
		return x
	}
	if !isStructured(x) {
		return x
	}
	b, err := json.Marshal(x)
	if err != nil {
		return x // 序列化失败（如含 chan/func）则退回普通打印
	}
	return string(b)
}

// isStructured 判断是否为适合展开的复合类型（不含字符串、时间等标量语义类型）。
func isStructured(x any) bool {
	t := reflect.TypeOf(x)
	if t == nil {
		return false
	}
	// 解引用指针后判断
	for t.Kind() == reflect.Ptr {
		t = t.Elem()
	}
	switch t.Kind() {
	case reflect.Struct, reflect.Map, reflect.Slice, reflect.Array:
		return true
	default:
		return false
	}
}
